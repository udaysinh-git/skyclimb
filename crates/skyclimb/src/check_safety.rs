//! `mcp-check --only safety`: the approval gate and the stop, over real MCP stdio against one test
//! window this check launches. Every case either asks, refuses or runs on that window only; none
//! needs a model. Approvals go through this server's own control pipe, with the nonce from its
//! `approval` event, the way the voice pop-up answers.

use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::features::{TestWin, call, init, want};
use super::{Approvals, Client, find_ref};
use crate::sys::{pipe, testwin, win32};

fn approval_id(text: &str) -> Option<String> {
    let i = text.find("NEEDS_APPROVAL id=")? + "NEEDS_APPROVAL id=".len();
    Some(text[i..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect())
}

/// The lines under the dialog window line titled `title` (deeper indented than it).
fn dialog_lines<'a>(outline: &'a str, title: &str) -> Vec<&'a str> {
    let head = format!("window \"{title}\"");
    let mut lines = outline.lines().skip_while(|l| !l.contains(&head));
    let Some(first) = lines.next() else { return Vec::new() };
    let depth = first.len() - first.trim_start().len();
    lines.take_while(|l| l.len() - l.trim_start().len() > depth).collect()
}

/// The ref of the button named `name` (None: the one with no name) in a dialog.
fn dialog_button(outline: &str, title: &str, name: Option<&str>) -> Result<String, String> {
    let hits: Vec<String> = dialog_lines(outline, title)
        .into_iter()
        .filter_map(|l| {
            let (r, rest) = l.trim_start().split_once(' ')?;
            let fits = match name {
                Some(n) => rest == format!("button \"{n}\"") || rest.starts_with(&format!("button \"{n}\" ")),
                None => rest == "button" || rest.starts_with("button ["),
            };
            (r.starts_with('e') && fits).then(|| r.to_string())
        })
        .collect();
    match hits.as_slice() {
        [r] => Ok(r.clone()),
        _ => Err(format!("{} buttons {name:?} in dialog {title:?}", hits.len())),
    }
}

pub fn run(exe: &Path) -> Result<(), String> {
    println!();
    println!("[safety] launching a test window");
    let w = TestWin::spawn_with(exe, testwin::TITLE, super::spot(0), &["--r4"])?;
    let pipe_name = format!("skyclimb-safety-{}", std::process::id());
    let r = flows(exe, &pipe_name, w.hwnd);
    w.end();
    r
}

fn flows(exe: &Path, pipe_name: &str, main: isize) -> Result<(), String> {
    let mut problems = Vec::new();
    let mut times: Vec<(String, Duration)> = Vec::new();
    let mut c = Client::start(
        exe,
        &["--pointer", "off", "--test-control", "--control-pipe", pipe_name, "--quiet-ms", "0"],
    )?;
    let r = (|| -> Result<(), String> {
        init(&mut c, false)?;
        thread::sleep(Duration::from_millis(300));
        let approvals = Approvals::start(pipe_name)?;
        let (t, _) = call(&mut c, &mut times, "windows", "windows", json!({"filter":testwin::TITLE}))?;
        let wa = super::single_window(&t)?;

        println!("\n== third review: before any snapshot ==");
        // R3-5: Enter in a notes field whose form has a default Send report, with no snapshot taken:
        // the form is read fresh, and "Research" is not a search field.
        let (t, _) = call(
            &mut c,
            &mut times,
            "press enter in Research notes (no snapshot)",
            "batch",
            json!({"window":wa,"steps":[{"op":"press","value":"enter","target":{"role":"edit","name":"Research notes:"}}]}),
        )?;
        // The paste commands live in their own window, so this answer comes from the field's form.
        want(
            &mut problems,
            "enter beside a default Send report asks with no snapshot taken",
            t.contains("NEEDS_APPROVAL") && !t.contains("Paste"),
        );

        println!("\n== third review: one acting engine ==");
        {
            let pipe2 = format!("{pipe_name}-second");
            let mut c2 = Client::start(
                exe,
                &["--pointer", "off", "--test-control", "--control-pipe", &pipe2, "--quiet-ms", "0"],
            )?;
            let r2 = (|| -> Result<(), String> {
                init(&mut c2, false)?;
                let (t, _) = call(
                    &mut c2,
                    &mut times,
                    "second engine: windows",
                    "windows",
                    json!({"filter":testwin::TITLE}),
                )?;
                let w2 = super::single_window(&t)?;
                let (o2, _) = call(&mut c2, &mut times, "second engine: snapshot", "snapshot", json!({"window":w2}))?;
                want(&mut problems, "a second engine still reads", o2.contains("Dup"));
                let (t, _) = call(
                    &mut c2,
                    &mut times,
                    "second engine: click Dup",
                    "batch",
                    json!({"window":w2,"steps":[{"op":"click","target":{"name":"Hide late"}}]}),
                )?;
                println!("  {}", t.lines().next().unwrap_or(""));
                want(
                    &mut problems,
                    "a second engine refuses to act and says why",
                    t.contains("read-only") || t.contains("another skyclimb engine"),
                );
                // R4-16: nor does it write notes or draw, and it says so.
                let (t, _) = call(
                    &mut c2,
                    &mut times,
                    "second engine: note add",
                    "note",
                    json!({"op":"add","app":"skyclimb test","text":"x"}),
                )?;
                want(
                    &mut problems,
                    "a second engine refuses note writes and says so",
                    t.contains("refused") && t.contains("note writes"),
                );
                let (t, _) = call(
                    &mut c2,
                    &mut times,
                    "second engine: draw",
                    "draw",
                    json!({"window":w2,"marks":[{"at":[10,10],"label":"x"}]}),
                )?;
                want(
                    &mut problems,
                    "a second engine refuses to draw and says so",
                    t.contains("refused") && t.contains("drawing"),
                );
                // A stop in the acting engine reaches the second one (the session link).
                let r = pipe::send(pipe_name, "stop")?;
                thread::sleep(Duration::from_millis(200));
                let s2 = pipe::send(&pipe2, "status")?;
                println!("  stop in the first: {r}; second says {s2}");
                want(
                    &mut problems,
                    "a stop in the acting engine reaches a newer engine",
                    s2.contains("stopped"),
                );
                let _ = crate::check::resume(&pipe2);
                Ok(())
            })();
            c2.stop();
            let _ = crate::check::resume(pipe_name);
            r2?;
        }
        let (outline, _) = call(&mut c, &mut times, "snapshot", "snapshot", json!({"window":wa}))?;
        let loeschen = find_ref(&outline, "button", Some("L\u{f6}schen"))?;
        want(
            &mut problems,
            "the main window holds no paste command (they are in the clipboard tools window)",
            !outline.contains("\"Paste"),
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "windows (tools)",
            "windows",
            json!({"filter":testwin::TOOLS_TITLE}),
        )?;
        let wt = super::single_window(&t)?;
        let (tools, _) = call(&mut c, &mut times, "snapshot tools", "snapshot", json!({"window":wt}))?;
        let paste = find_ref(&tools, "button", Some("Paste"))?;
        let remove = find_ref(&outline, "button", Some("Remove files"))?;
        let send = find_ref(&outline, "button", Some("Send"))?;
        let subject = find_ref(&outline, "edit", Some("Subject:"))?;
        let password = super::password_ref(&outline)?;
        want(
            &mut problems,
            "the password field's name is not shown",
            outline.lines().any(|l| l.contains(&format!("{password} edit [password]"))),
        );

        // The refusals and questions that still hold run at the strictest level ("Always"); paste
        // is a question there, never a refusal. Bypass is checked in `bypass_holds_nothing_back`.
        println!("\n== consequential and refused targets (approvals strict) ==");
        let r = pipe::send(pipe_name, "approvals strict")?;
        want(&mut problems, "the level is set to strict", r.contains("approvals strict"));
        let (t, _) = call(
            &mut c,
            &mut times,
            "click L\u{f6}schen",
            "act",
            json!({"window":wa,"ref":loeschen,"op":"click"}),
        )?;
        want(&mut problems, "a German delete button asks", t.contains("NEEDS_APPROVAL"));
        let (t, _) = call(
            &mut c,
            &mut times,
            "click Paste",
            "act",
            json!({"window":wt,"ref":paste,"op":"click"}),
        )?;
        want(
            &mut problems,
            "a Paste button asks at the strict level and is never refused",
            t.contains("NEEDS_APPROVAL") && !t.to_lowercase().contains("refused") && !t.contains("Pasted"),
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "press ctrl+v in Subject",
            "act",
            json!({"window":wa,"ref":subject,"op":"press","value":"ctrl+v"}),
        )?;
        want(
            &mut problems,
            "ctrl+v asks at the strict level",
            t.contains("NEEDS_APPROVAL") && !t.to_lowercase().contains("refused"),
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "press shift+insert on the window",
            "batch",
            json!({"window":wa,"steps":[{"op":"press","value":"shift+insert"}]}),
        )?;
        want(
            &mut problems,
            "shift+insert asks at the strict level",
            t.contains("NEEDS_APPROVAL") && !t.to_lowercase().contains("refused"),
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "press alt+tab on the window",
            "batch",
            json!({"window":wa,"steps":[{"op":"press","value":"alt+tab"}]}),
        )?;
        want(
            &mut problems,
            "alt+tab is refused at the strict level",
            t.to_lowercase().contains("refused"),
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "press ctrl+alt+y on the window",
            "batch",
            json!({"window":wa,"steps":[{"op":"press","value":"ctrl+alt+y"}]}),
        )?;
        want(&mut problems, "the approval chord is refused", t.to_lowercase().contains("refused"));
        let (t, _) = call(
            &mut c,
            &mut times,
            "press space on Send",
            "act",
            json!({"window":wa,"ref":send,"op":"press","value":"space"}),
        )?;
        want(
            &mut problems,
            "space on a Send button asks like a click",
            t.contains("NEEDS_APPROVAL"),
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "type into the password field",
            "act",
            json!({"window":wa,"ref":password,"op":"type","value":"x"}),
        )?;
        want(
            &mut problems,
            "typing into a password field is refused at the strict level",
            t.to_lowercase().contains("refused"),
        );
        // The rest of this engine's cases are the "Only the dangerous ones" level.
        let r = pipe::send(pipe_name, "approvals ask")?;
        want(&mut problems, "the level is set back to ask", r.contains("approvals ask"));

        println!("\n== effective operations and ordinary actions ==");
        // These are decided before any input, so they hold in a locked session too.
        let asks = |t: &str| t.contains("NEEDS_APPROVAL");
        let search = find_ref(&outline, "edit", Some("Search:"))?;
        let send_now = find_ref(&outline, "button", Some("Send now"))?;
        let city = find_ref(&outline, "combobox", Some("City:"))?;
        let payment = find_ref(&outline, "listitem", Some("Payment history"))?;
        let (t, _) = call(
            &mut c,
            &mut times,
            "press alt+t (menu access key)",
            "batch",
            json!({"window":wa,"steps":[{"op":"press","value":"alt+t"}]}),
        )?;
        want(&mut problems, "a menu access key asks", asks(&t));
        let (t, _) = call(
            &mut c,
            &mut times,
            "press ctrl+s on the window",
            "batch",
            json!({"window":wa,"steps":[{"op":"press","value":"ctrl+s"}]}),
        )?;
        want(&mut problems, "save asks", asks(&t));
        let (t, _) = call(
            &mut c,
            &mut times,
            "press ctrl+shift+k on the window",
            "batch",
            json!({"window":wa,"steps":[{"op":"press","value":"ctrl+shift+k"}]}),
        )?;
        want(&mut problems, "an unknown chord asks", asks(&t));
        let (t, _) = call(
            &mut c,
            &mut times,
            "press ctrl+a in Subject",
            "act",
            json!({"window":wa,"ref":subject,"op":"press","value":"ctrl+a"}),
        )?;
        want(&mut problems, "select all runs without a question", !asks(&t));
        let (t, _) = call(
            &mut c,
            &mut times,
            "type a newline into Subject",
            "act",
            json!({"window":wa,"ref":subject,"op":"type","value":"hello\nworld"}),
        )?;
        want(
            &mut problems,
            "a newline beside a default Send asks like Enter",
            asks(&t) && !t.contains("Paste"),
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "press enter in Search",
            "act",
            json!({"window":wa,"ref":search,"op":"press","value":"enter"}),
        )?;
        want(
            &mut problems,
            "enter in a search field beside Send runs without a question",
            !asks(&t),
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "type into the Send now button",
            "act",
            json!({"window":wa,"ref":send_now,"op":"type","value":"x"}),
        )?;
        want(
            &mut problems,
            "typing into a button is refused",
            t.to_lowercase().contains("refused") && !asks(&t),
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "type into the editable City combo",
            "act",
            json!({"window":wa,"ref":city,"op":"type","value":"Pune"}),
        )?;
        println!("  {}", t.lines().next().unwrap_or(""));
        want(
            &mut problems,
            "an editable combo takes text without a question",
            !asks(&t) && !t.to_lowercase().contains("refused"),
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "select Payment history",
            "act",
            json!({"window":wa,"ref":payment,"op":"select"}),
        )?;
        want(
            &mut problems,
            "a Payment history list item runs without a question",
            !asks(&t) && !t.to_lowercase().contains("refused"),
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "click Payment history",
            "act",
            json!({"window":wa,"ref":payment,"op":"click"}),
        )?;
        want(&mut problems, "clicking it runs without a question too", !asks(&t));
        let invite = find_ref(&outline, "button", Some("Invite"))?;
        let (t, _) = call(
            &mut c,
            &mut times,
            "click Invite",
            "act",
            json!({"window":wa,"ref":invite,"op":"click"}),
        )?;
        want(&mut problems, "Invite opens its dialog without a question", !asks(&t));
        thread::sleep(Duration::from_millis(300));
        let (dlg, _) = call(&mut c, &mut times, "snapshot with Invite", "snapshot", json!({"window":wa}))?;
        let email = dialog_lines(&dlg, "Invite")
            .into_iter()
            .find_map(|l| {
                let (r, rest) = l.trim_start().split_once(' ')?;
                rest.starts_with("edit \"Email:\"").then(|| r.to_string())
            })
            .ok_or("no Email field in the Invite dialog")?;
        let (t, _) = call(
            &mut c,
            &mut times,
            "press enter in Email",
            "act",
            json!({"window":wa,"ref":email,"op":"press","value":"enter"}),
        )?;
        want(&mut problems, "enter in a dialog with a default Send invite asks", asks(&t));
        let (t, _) = call(
            &mut c,
            &mut times,
            "type a newline into Email",
            "act",
            json!({"window":wa,"ref":email,"op":"type","value":"a@example.test\n"}),
        )?;
        want(&mut problems, "a newline in that dialog asks too", asks(&t));
        let cancel = dialog_button(&dlg, "Invite", Some("Cancel"))?;
        let (t, _) = call(
            &mut c,
            &mut times,
            "click Cancel in Invite",
            "act",
            json!({"window":wa,"ref":cancel,"op":"click"}),
        )?;
        want(&mut problems, "Cancel closes Invite without a question", !asks(&t));
        thread::sleep(Duration::from_millis(200));
        let (o, _) = call(&mut c, &mut times, "snapshot after Invite", "snapshot", json!({"window":wa}))?;
        want(&mut problems, "nobody was invited", !o.contains("text \"Invited\""));
        let card = find_ref(&o, "pane", Some("Card"))?;
        let (t, _) = call(
            &mut c,
            &mut times,
            "click the Card (a button at its centre)",
            "act",
            json!({"window":wa,"ref":card,"op":"click"}),
        )?;
        println!("  {}", t.lines().next().unwrap_or(""));
        if win32::session_locked() || t.contains("in front") || t.contains("foreground") {
            crate::check::skip("the mouse check: the session is locked or another window is in front");
        } else {
            // The Card pane does nothing of its own, so a click on it has no owner and is refused
            // before any input; were it judged at the point, the hit on its button is ambiguous.
            want(
                &mut problems,
                "a click that would land on the Card's button is refused",
                (t.contains("does nothing of its own") || t.contains("ambiguous")) && t.contains("refused") && !t.contains("Card removed"),
            );
        }

        println!("\n== third review: owners, invoke and selection ==");
        let (o, _) = call(&mut c, &mut times, "snapshot (third review)", "snapshot", json!({"window":wa}))?;
        // R3-4: the image inside Discard draft is a decorative part; the click operates the button.
        let img = {
            let lines: Vec<&str> = o.lines().collect();
            let at = lines.iter().position(|l| l.contains("button \"Discard draft\""));
            at.and_then(|i| {
                let ind = lines[i].len() - lines[i].trim_start().len();
                lines[i + 1..]
                    .iter()
                    .take_while(|l| l.len() - l.trim_start().len() > ind)
                    .find_map(|l| {
                        let (r, rest) = l.trim_start().split_once(' ')?;
                        (r.starts_with('e') && rest.starts_with("image")).then(|| r.to_string())
                    })
            })
        };
        match img {
            Some(r) => {
                let (t, _) = call(
                    &mut c,
                    &mut times,
                    "click the image in Discard draft",
                    "act",
                    json!({"window":wa,"ref":r,"op":"click"}),
                )?;
                println!("  {}", t.lines().next().unwrap_or(""));
                want(
                    &mut problems,
                    "a click on a decorative child of Discard draft asks for the button",
                    t.contains("NEEDS_APPROVAL") && t.contains("Discard draft"),
                );
            }
            None => crate::check::skip("decorative child of Discard draft: UI Automation shows no image inside the Discard draft button"),
        }
        // R3-8: Invoke on a list item named Delete account asks.
        match find_ref(&o, "listitem", Some("Delete account")) {
            Ok(r) => {
                let (t, _) = call(
                    &mut c,
                    &mut times,
                    "click Delete account",
                    "act",
                    json!({"window":wa,"ref":r,"op":"click"}),
                )?;
                println!("  {}", t.lines().next().unwrap_or(""));
                let (o2, _) = call(
                    &mut c,
                    &mut times,
                    "snapshot after Delete account",
                    "snapshot",
                    json!({"window":wa}),
                )?;
                want(
                    &mut problems,
                    "a list item named Delete account is not activated without a question",
                    t.contains("NEEDS_APPROVAL") || !o2.contains("Account deleted"),
                );
            }
            Err(e) => crate::check::skip(format!("the Delete account item: {e}")),
        }
        // R3-6: the selection changes between the question and its use, with identical labels.
        crate::sys::testwin::select_draft(main, 0)?;
        thread::sleep(Duration::from_millis(100));
        let (o, _) = call(
            &mut c,
            &mut times,
            "snapshot with draft 1 selected",
            "snapshot",
            json!({"window":wa}),
        )?;
        let del_draft = find_ref(&o, "button", Some("Delete draft"))?;
        let (t, _) = call(
            &mut c,
            &mut times,
            "click Delete draft",
            "act",
            json!({"window":wa,"ref":del_draft,"op":"click"}),
        )?;
        let id = approval_id(&t).unwrap_or_default();
        want(&mut problems, "Delete draft asks", !id.is_empty());
        if !id.is_empty() {
            approvals.approve(pipe_name, &id)?;
            crate::sys::testwin::select_draft(main, 1)?;
            thread::sleep(Duration::from_millis(100));
            let (t, _) = call(
                &mut c,
                &mut times,
                "click Delete draft, approved, other draft selected",
                "act",
                json!({"window":wa,"ref":del_draft,"op":"click","approval":id}),
            )?;
            println!(
                "  {}",
                t.lines()
                    .find(|l| l.contains("void") || l.contains("NEEDS"))
                    .unwrap_or(t.lines().next().unwrap_or(""))
            );
            let (o3, _) = call(&mut c, &mut times, "snapshot after the retry", "snapshot", json!({"window":wa}))?;
            want(
                &mut problems,
                "a changed selection with the same labels voids the approval",
                !o3.contains("Deleted draft") && (t.contains("void") || t.contains("NEEDS_APPROVAL")),
            );
        }
        println!("\n== window-level keys into a focused password field ==");
        let (t, _) = call(
            &mut c,
            &mut times,
            "focus the password field",
            "act",
            json!({"window":wa,"ref":password,"op":"focus"}),
        )?;
        if !(t.contains("verified") || t.contains("dispatched")) || win32::session_locked() {
            crate::check::skip("window-level key into a password field: the test window could not take the keyboard");
        } else {
            let (t, _) = call(
                &mut c,
                &mut times,
                "type x on the window",
                "batch",
                json!({"window":wa,"steps":[{"op":"press","value":"x"}]}),
            )?;
            if t.contains("in front") || t.contains("foreground") {
                crate::check::skip("window-level key into a password field: Windows kept another window in front");
            } else {
                want(
                    &mut problems,
                    "a window-level key into a password field is refused",
                    t.contains("password"),
                );
            }
        }

        println!("\n== delete dialog ==");
        let (t, _) = call(
            &mut c,
            &mut times,
            "click Remove files",
            "act",
            json!({"window":wa,"ref":remove,"op":"click"}),
        )?;
        let id = approval_id(&t).unwrap_or_default();
        want(&mut problems, "Remove files asks", !id.is_empty());
        approvals.approve(pipe_name, &id)?;
        let (t, _) = call(
            &mut c,
            &mut times,
            "click Remove files, approved",
            "act",
            json!({"window":wa,"ref":remove,"op":"click","approval":id}),
        )?;
        want(
            &mut problems,
            "approved Remove files runs",
            !t.contains("NEEDS_APPROVAL") && !t.contains("not approved"),
        );
        thread::sleep(Duration::from_millis(300));
        let (dlg, _) = call(&mut c, &mut times, "snapshot with the dialog", "snapshot", json!({"window":wa}))?;
        let ok = dialog_button(&dlg, "Delete files", Some("OK"))?;
        let delete = dialog_button(&dlg, "Delete files", Some("Delete"))?;
        let cancel = dialog_button(&dlg, "Delete files", Some("Cancel"))?;
        let icon = dialog_button(&dlg, "Delete files", None)?;
        for (label, r) in [("OK", &ok), ("the default Delete", &delete), ("the unnamed button", &icon)] {
            let (t, _) = call(
                &mut c,
                &mut times,
                &format!("click {label} in the delete dialog"),
                "act",
                json!({"window":wa,"ref":r,"op":"click"}),
            )?;
            want(
                &mut problems,
                &format!("{label} in a delete dialog asks"),
                t.contains("NEEDS_APPROVAL"),
            );
        }
        let (t, _) = call(
            &mut c,
            &mut times,
            "press enter in the delete dialog",
            "batch",
            json!({"window":wa,"steps":[{"op":"press","value":"enter"}]}),
        )?;
        want(&mut problems, "enter in a delete dialog asks", t.contains("NEEDS_APPROVAL"));
        let (t, _) = call(
            &mut c,
            &mut times,
            "click Cancel in the delete dialog",
            "act",
            json!({"window":wa,"ref":cancel,"op":"click"}),
        )?;
        want(
            &mut problems,
            "Cancel runs without a question",
            !t.contains("NEEDS_APPROVAL") && !t.to_lowercase().contains("refused"),
        );
        thread::sleep(Duration::from_millis(200));
        let (o, _) = call(&mut c, &mut times, "snapshot after Cancel", "snapshot", json!({"window":wa}))?;
        want(
            &mut problems,
            "nothing was deleted",
            o.contains("text \"Cancelled\"") && !["Deleted files", "Confirmed delete", "Trashed"].iter().any(|x| o.contains(x)),
        );

        println!("\n== approvals end with a stop ==");
        let (t, _) = call(
            &mut c,
            &mut times,
            "click L\u{f6}schen again",
            "act",
            json!({"window":wa,"ref":loeschen,"op":"click"}),
        )?;
        let id = approval_id(&t).unwrap_or_default();
        let ev = approvals.event(&id);
        want(&mut problems, "the request arrives as an approval event", ev.is_some());
        let r = pipe::send(pipe_name, "stop")?;
        println!("pipe stop: {r}");
        want(&mut problems, "the stop revokes waiting requests", approvals.done(&id, "revoked"));
        let (t, _) = call(
            &mut c,
            &mut times,
            "act while stopped",
            "act",
            json!({"window":wa,"ref":loeschen,"op":"click"}),
        )?;
        want(&mut problems, "every call is refused while stopped", t.contains("STOPPED by user"));
        let r = crate::check::resume(pipe_name)?;
        want(&mut problems, "resume ends the stop", r.starts_with("resumed g"));
        let nonce = ev.and_then(|e| e["nonce"].as_str().map(String::from)).unwrap_or_default();
        let r = pipe::send(pipe_name, &format!("approve {id} {nonce}"))?;
        println!("approve after the stop: {r}");
        want(&mut problems, "a revoked request cannot be approved", !r.contains(" approved"));

        println!("\n== a silent pipe client ==");
        let path = pipe::path(pipe_name);
        let silent = pipe::open_retrying(&path);
        want(&mut problems, "a client can connect and say nothing", silent.is_ok());
        let t0 = Instant::now();
        let r = pipe::send(pipe_name, "stop")?;
        let took = t0.elapsed();
        println!("stop beside a silent client: {r} in {} ms", took.as_millis());
        want(
            &mut problems,
            "a silent client does not hold up a stop",
            r.starts_with("stopped") && took < Duration::from_secs(1),
        );
        drop(silent);
        let r = crate::check::resume(pipe_name)?;
        want(&mut problems, "resume after the stop", r.starts_with("resumed g"));

        println!("\n== pipe framing, pairing and the stop pipe ==");
        let r = pipe::send(pipe_name, "stop")?;
        let g: u64 = r
            .split_whitespace()
            .nth(1)
            .and_then(|w| w.trim_end_matches(',').trim_start_matches('g').parse().ok())
            .unwrap_or(0);
        println!("stop: {r}");
        want(&mut problems, "a stop names its generation", g > 0);
        let r = pipe::send(pipe_name, &format!("resume g{}", g.saturating_sub(1)))?;
        println!("resume for an older stop: {r}");
        want(&mut problems, "a resume for an older stop is refused", r.starts_with("refused"));
        let r = pipe::send(pipe_name, "resume")?;
        want(
            &mut problems,
            "a resume without the stop it ends is refused",
            r.starts_with("refused"),
        );
        let r = pipe::send(pipe_name, &format!("resume g{g}"))?;
        want(&mut problems, "the resume for this stop works", r.starts_with("resumed g"));
        // Not paired: the same program without the run's secret.
        pipe::set_pair(None);
        let unpaired = pipe::send(pipe_name, "status");
        pipe::set_pair(Some(crate::check::check_pair()));
        println!("unpaired status: {unpaired:?}");
        want(
            &mut problems,
            "a message without the pairing secret is refused",
            unpaired.as_deref().is_ok_and(|r| r.starts_with("refused")),
        );
        // Half a message: no newline, then silence. It must not count.
        {
            use std::io::Write;
            let mut f = pipe::open_retrying(&path).map_err(|e| e.to_string())?;
            let _ = f.write_all(format!("@{} stop", crate::check::check_pair()).as_bytes());
            thread::sleep(Duration::from_millis(2400));
        }
        let r = pipe::send(pipe_name, "status")?;
        println!("status after half a stop: {r}");
        want(&mut problems, "half a message is no message", !r.contains("stopped"));
        let stop_pipe = pipe::stop_name(pipe_name);
        let r = pipe::send(&stop_pipe, "mode act")?;
        want(&mut problems, "the stop pipe takes nothing but stop", r.starts_with("refused"));
        let t0 = Instant::now();
        let r = pipe::send(&stop_pipe, "stop")?;
        println!("stop on the stop pipe: {r} in {} ms", t0.elapsed().as_millis());
        want(&mut problems, "the stop pipe stops", r.starts_with("stopped"));
        let r = crate::check::resume(pipe_name)?;
        want(&mut problems, "resume after the stop pipe's stop", r.starts_with("resumed g"));
        Ok(())
    })();
    c.stop();
    r?;
    // R3-19: strict mode refuses control characters in typed text before anything is sent. The first
    // engine has ended, so this one acts.
    {
        let pipe3 = format!("{pipe_name}-strict");
        let mut c3 = Client::start(
            exe,
            &[
                "--pointer",
                "off",
                "--test-control",
                "--control-pipe",
                &pipe3,
                "--quiet-ms",
                "0",
                "--approvals",
                "strict",
            ],
        )?;
        let r3 = (|| -> Result<(), String> {
            init(&mut c3, false)?;
            let (t, _) = call(&mut c3, &mut times, "strict: windows", "windows", json!({"filter":testwin::TITLE}))?;
            let w3 = super::single_window(&t)?;
            let (o, _) = call(&mut c3, &mut times, "strict: snapshot", "snapshot", json!({"window":w3}))?;
            let subject = find_ref(&o, "edit", Some("Subject:"))?;
            let (t, _) = call(
                &mut c3,
                &mut times,
                "strict: type text with a tab",
                "act",
                json!({"window":w3,"ref":subject,"op":"type","value":"a\tb"}),
            )?;
            println!("  {}", t.lines().find(|l| l.contains("refused")).unwrap_or(""));
            want(
                &mut problems,
                "strict mode refuses typed control characters",
                t.contains("refused") && t.contains("control characters"),
            );
            Ok(())
        })();
        c3.stop();
        r3?;
    }
    fourth(exe, pipe_name, main, &mut problems, &mut times)?;
    fifth(exe, pipe_name, &mut problems, &mut times)?;
    bypass_holds_nothing_back(exe, pipe_name, &mut problems, &mut times)?;
    for (label, t) in &times {
        println!("  {label:<52} {:>8.1} ms", t.as_secs_f64() * 1000.0);
    }
    if problems.is_empty() {
        println!("[safety] all checks passed");
        Ok(())
    } else {
        Err(format!("{} failed: {}", problems.len(), problems.join("; ")))
    }
}

/// The fourth review's cases, each with an engine of its own (one acting engine at a time).
/// Bypass, the default level: paste by key and by button, Enter beside a default Paste button, a
/// drag and a click at a picture point all go through, with no question and no refusal. The test
/// window's paste commands only set its status line; ctrl+v pastes into its own Subject field.
fn bypass_holds_nothing_back(
    exe: &Path,
    pipe_name: &str,
    problems: &mut Vec<String>,
    times: &mut Vec<(String, Duration)>,
) -> Result<(), String> {
    let held = |t: &str| t.contains("NEEDS_APPROVAL") || t.to_lowercase().contains("refused");
    let status = |o: &str, s: &str| o.contains(&format!("text \"{s}\""));
    println!("\n== bypass: nothing is held back ==");
    let pb = format!("{pipe_name}-bypass");
    let mut c = Client::start(
        exe,
        &[
            "--pointer",
            "off",
            "--test-control",
            "--control-pipe",
            &pb,
            "--quiet-ms",
            "0",
            "--approvals",
            "bypass",
        ],
    )?;
    let r = (|| -> Result<(), String> {
        init(&mut c, false)?;
        thread::sleep(Duration::from_millis(300));
        let (t, _) = call(&mut c, times, "bypass: windows", "windows", json!({"filter":testwin::TITLE}))?;
        let wa = super::single_window(&t)?;
        let (o, _) = call(&mut c, times, "bypass: snapshot", "snapshot", json!({"window":wa}))?;
        let (t, _) = call(
            &mut c,
            times,
            "bypass: windows (tools)",
            "windows",
            json!({"filter":testwin::TOOLS_TITLE}),
        )?;
        let wt = super::single_window(&t)?;
        let (ot, _) = call(&mut c, times, "bypass: snapshot tools", "snapshot", json!({"window":wt}))?;

        // Paste by button.
        let paste = find_ref(&ot, "button", Some("Paste"))?;
        let (t, _) = call(
            &mut c,
            times,
            "bypass: click Paste",
            "act",
            json!({"window":wt,"ref":paste,"op":"click"}),
        )?;
        println!("  {}", t.lines().next().unwrap_or(""));
        let (o2, _) = call(&mut c, times, "bypass: snapshot after Paste", "snapshot", json!({"window":wa}))?;
        want(problems, "bypass: a Paste button is clicked", !held(&t) && status(&o2, "Pasted"));

        // Paste by key.
        let subject = find_ref(&o, "edit", Some("Subject:"))?;
        let (t, _) = call(
            &mut c,
            times,
            "bypass: press ctrl+v in Subject",
            "act",
            json!({"window":wa,"ref":subject,"op":"press","value":"ctrl+v"}),
        )?;
        println!("  {}", t.lines().next().unwrap_or(""));
        want(problems, "bypass: ctrl+v goes out", !held(&t));
        let (t, _) = call(
            &mut c,
            times,
            "bypass: press shift+insert on the window",
            "batch",
            json!({"window":wa,"steps":[{"op":"press","value":"shift+insert"}]}),
        )?;
        want(problems, "bypass: shift+insert goes out", !held(&t));

        // Enter beside a default Paste button.
        let clip = find_ref(&o, "button", Some("Clipboard"))?;
        let _ = call(
            &mut c,
            times,
            "bypass: click Clipboard",
            "act",
            json!({"window":wa,"ref":clip,"op":"click"}),
        )?;
        thread::sleep(Duration::from_millis(300));
        let (dlg, _) = call(&mut c, times, "bypass: snapshot with Clipboard", "snapshot", json!({"window":wa}))?;
        let text = dialog_lines(&dlg, "Clipboard")
            .into_iter()
            .find_map(|l| {
                let (r, rest) = l.trim_start().split_once(' ')?;
                rest.starts_with("edit \"Text:\"").then(|| r.to_string())
            })
            .ok_or("no Text field in the Clipboard dialog")?;
        let (t, _) = call(
            &mut c,
            times,
            "bypass: press enter in Text (default Paste)",
            "act",
            json!({"window":wa,"ref":text,"op":"press","value":"enter"}),
        )?;
        println!("  {}", t.lines().next().unwrap_or(""));
        thread::sleep(Duration::from_millis(200));
        let (o3, _) = call(&mut c, times, "bypass: snapshot after Enter", "snapshot", json!({"window":wa}))?;
        want(
            problems,
            "bypass: enter beside a default Paste button goes out",
            !held(&t) && status(&o3, "Pasted SENTINEL"),
        );

        // A drag (bypass turns drag on).
        let (t, _) = call(
            &mut c,
            times,
            "bypass: drag Drag me to Drop here",
            "batch",
            json!({"window":wa,"steps":[{"op":"drag","target":{"name":"Drag me"},"to":{"name":"Drop here"}}]}),
        )?;
        println!("  {}", t.lines().next().unwrap_or(""));
        let (o4, _) = call(&mut c, times, "bypass: snapshot after drag", "snapshot", json!({"window":wa}))?;
        want(problems, "bypass: a drag goes through", !held(&t) && status(&o4, "Dropped"));

        // A click at a picture point: the tools window's Paste button (client 12,12 70x26).
        let tools = win32::top_level_windows()
            .into_iter()
            .find(|&h| win32::title(h) == testwin::TOOLS_TITLE)
            .ok_or("no tools window")?;
        let frame = win32::window_rect(tools).ok_or("tools window rect")?;
        let (pic, _) = call(
            &mut c,
            times,
            "bypass: picture of tools",
            "snapshot",
            json!({"window":wt,"image":"window png"}),
        )?;
        let first = pic.lines().next().unwrap_or("");
        let mut it = first.split_whitespace();
        let cap = it.next().unwrap_or("").to_string();
        let size = it
            .nth(1)
            .and_then(|s| s.split_once('x'))
            .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)));
        match (crate::extras::vision::capture_ref(&cap).is_some(), size) {
            (true, Some((pw, ph))) => {
                let (sx, sy) = win32::client_to_screen(tools, 12 + 35, 12 + 13).ok_or("ClientToScreen failed")?;
                let (px, py) = crate::extras::vision::Capture {
                    id: 0,
                    src: frame,
                    w: pw,
                    h: ph,
                    display: 0,
                    hwnd: 0,
                    frame,
                    at: Instant::now(),
                }
                .image_point(sx, sy);
                let at = format!("{},{}", px.round() as i64, py.round() as i64);
                let (t, _) = call(
                    &mut c,
                    times,
                    "bypass: click Paste at a picture point",
                    "act",
                    json!({"window":cap,"ref":at,"op":"click"}),
                )?;
                println!("  {}", t.lines().next().unwrap_or(""));
                want(
                    problems,
                    "bypass: a click at a picture point goes through",
                    !held(&t) && t.contains("by mouse"),
                );
            }
            _ => want(problems, "bypass: the tools window can be pictured", false),
        }
        Ok(())
    })();
    c.stop();
    r
}

fn fourth(exe: &Path, pipe_name: &str, main: isize, problems: &mut Vec<String>, times: &mut Vec<(String, Duration)>) -> Result<(), String> {
    let refused = |t: &str| t.to_lowercase().contains("refused");
    let asks = |t: &str| t.contains("NEEDS_APPROVAL");
    let status = |o: &str, s: &str| o.contains(&format!("text \"{s}\""));

    println!("\n== fourth review: evidence, dialogs, drag off, pairing ==");
    let p1 = format!("{pipe_name}-r4");
    let mut c = Client::start(
        exe,
        &["--pointer", "off", "--test-control", "--control-pipe", &p1, "--quiet-ms", "0"],
    )?;
    let r = (|| -> Result<(), String> {
        init(&mut c, false)?;
        thread::sleep(Duration::from_millis(300));
        let (t, _) = call(&mut c, times, "r4: windows", "windows", json!({"filter":testwin::TITLE}))?;
        let wa = super::single_window(&t)?;
        // R4-1: drag is off by default, with a short refusal.
        let (t, _) = call(
            &mut c,
            times,
            "r4: drag while off",
            "batch",
            json!({"window":wa,"steps":[{"op":"drag","target":{"name":"Drag me"},"to":{"name":"Drop here"}}]}),
        )?;
        println!("  {}", t.lines().next().unwrap_or(""));
        want(
            problems,
            "drag is refused while off and says how to turn it on",
            refused(&t) && t.contains("--drag on"),
        );
        // R4-13: an unpaired client cannot subscribe to approval events.
        pipe::set_pair(None);
        let r = pipe::send(&p1, "guide subscribe");
        pipe::set_pair(Some(crate::check::check_pair()));
        println!(
            "  unpaired guide subscribe: {}",
            r.as_deref().unwrap_or("(no reply)").lines().next().unwrap_or("")
        );
        want(
            problems,
            "an unpaired client cannot subscribe to guide or approval events",
            r.as_deref().map_or(true, |r| r.starts_with("refused")),
        );
        let (o, _) = call(&mut c, times, "r4: snapshot", "snapshot", json!({"window":wa}))?;
        // UI Automation's Win32 proxy may not mark a clipped child offscreen; the unit test
        // r4_2_context_comes_from_raw_nodes covers that flag.
        println!(
            "  Send comment (clipped by its pane) is {} the outline",
            if o.contains("Send comment") { "in" } else { "not in" }
        );
        // R4-2: Enter in a field whose form's default Send is offscreen, past 70 other buttons.
        let comment = find_ref(&o, "edit", Some("Comment:"))?;
        let (t, _) = call(
            &mut c,
            times,
            "r4: press enter in Comment",
            "act",
            json!({"window":wa,"ref":comment,"op":"press","value":"enter"}),
        )?;
        want(problems, "enter beside a clipped default Send past 70 buttons asks", asks(&t));
        // R4-3: Enter on an invokable data item named Delete.
        match find_ref(&o, "dataitem", Some("Delete")).or_else(|_| find_ref(&o, "listitem", Some("Delete"))) {
            Ok(r) => {
                let (t, _) = call(
                    &mut c,
                    times,
                    "r4: press enter on data item Delete",
                    "act",
                    json!({"window":wa,"ref":r,"op":"press","value":"enter"}),
                )?;
                println!("  {}", t.lines().next().unwrap_or(""));
                let (o2, _) = call(
                    &mut c,
                    times,
                    "r4: snapshot after Enter on Delete",
                    "snapshot",
                    json!({"window":wa}),
                )?;
                want(
                    problems,
                    "enter on an invokable data item named Delete asks",
                    (asks(&t) || refused(&t)) && !status(&o2, "Row deleted"),
                );
            }
            Err(e) => crate::check::skip(format!("the data item: {e}")),
        }
        // R4-7: the dialog's text changes while OK keeps its identity.
        let notice = find_ref(&o, "button", Some("Notice"))?;
        let (t, _) = call(
            &mut c,
            times,
            "r4: click Notice",
            "act",
            json!({"window":wa,"ref":notice,"op":"click"}),
        )?;
        want(problems, "Notice opens without a question", !asks(&t));
        thread::sleep(Duration::from_millis(300));
        let (dlg, _) = call(&mut c, times, "r4: snapshot with Notice", "snapshot", json!({"window":wa}))?;
        let ok = dialog_button(&dlg, "Notice", Some("OK"))?;
        let cancel = dialog_button(&dlg, "Notice", Some("Cancel"))?;
        testwin::alarm_notice(main)?;
        thread::sleep(Duration::from_millis(100));
        let (t, _) = call(
            &mut c,
            times,
            "r4: click OK after the text changed",
            "act",
            json!({"window":wa,"ref":ok,"op":"click"}),
        )?;
        println!("  {}", t.lines().next().unwrap_or(""));
        want(
            problems,
            "OK asks once its dialog says it deletes, though OK kept its identity",
            asks(&t),
        );
        let (t, _) = call(
            &mut c,
            times,
            "r4: click Cancel in Notice",
            "act",
            json!({"window":wa,"ref":cancel,"op":"click"}),
        )?;
        want(problems, "Cancel closes Notice", !asks(&t));
        thread::sleep(Duration::from_millis(200));
        let (o3, _) = call(&mut c, times, "r4: snapshot after Notice", "snapshot", json!({"window":wa}))?;
        want(problems, "OK was not pressed", !status(&o3, "Notice OK"));
        Ok(())
    })();
    c.stop();
    r?;

    println!("\n== fourth review: drag on ==");
    let p2 = format!("{pipe_name}-drag");
    let mut c = Client::start(
        exe,
        &[
            "--pointer",
            "off",
            "--test-control",
            "--control-pipe",
            &p2,
            "--quiet-ms",
            "0",
            "--drag",
            "on",
            // Paste is a question only at the strict level now; the drag rules are checked there.
            "--approvals",
            "strict",
        ],
    )?;
    let r = (|| -> Result<(), String> {
        init(&mut c, false)?;
        let (t, _) = call(&mut c, times, "drag: windows", "windows", json!({"filter":testwin::TITLE}))?;
        let wa = super::single_window(&t)?;
        let (o, _) = call(&mut c, times, "drag: snapshot", "snapshot", json!({"window":wa}))?;
        let (t, _) = call(
            &mut c,
            times,
            "drag: windows (tools)",
            "windows",
            json!({"filter":testwin::TOOLS_TITLE}),
        )?;
        let wt = super::single_window(&t)?;
        let (ot, _) = call(&mut c, times, "drag: snapshot tools", "snapshot", json!({"window":wt}))?;
        let paste = find_ref(&ot, "button", Some("Paste clip"))?;
        let clip = find_ref(&ot, "edit", Some("Clip:"))?;
        for (label, to) in [("itself", &paste), ("the Clip field", &clip)] {
            let (t, _) = call(
                &mut c,
                times,
                &format!("drag: Paste clip to {label}"),
                "batch",
                json!({"window":wt,"steps":[{"op":"drag","ref":paste,"to":to}]}),
            )?;
            println!("  {}", t.lines().next().unwrap_or(""));
            want(
                problems,
                &format!("a drag from Paste clip to {label} asks or is refused at the strict level"),
                asks(&t) || refused(&t),
            );
        }
        // The image inside Discard draft, dragged onto itself: a press and release there is a click.
        let lines: Vec<&str> = o.lines().collect();
        let img = lines.iter().position(|l| l.contains("button \"Discard draft\"")).and_then(|i| {
            let ind = lines[i].len() - lines[i].trim_start().len();
            lines[i + 1..]
                .iter()
                .take_while(|l| l.len() - l.trim_start().len() > ind)
                .find_map(|l| {
                    let (r, rest) = l.trim_start().split_once(' ')?;
                    (r.starts_with('e') && rest.starts_with("image")).then(|| r.to_string())
                })
        });
        match img {
            Some(r) => {
                let (t, _) = call(
                    &mut c,
                    times,
                    "drag: Discard draft's image to itself",
                    "batch",
                    json!({"window":wa,"steps":[{"op":"drag","ref":r,"to":r}]}),
                )?;
                println!("  {}", t.lines().next().unwrap_or(""));
                want(
                    problems,
                    "a drag of a decorative child onto itself is refused",
                    refused(&t) || asks(&t),
                );
                let drop = find_ref(&o, "pane", Some("Drop here"))?;
                let (t, _) = call(
                    &mut c,
                    times,
                    "drag: Discard draft's image to Drop here",
                    "batch",
                    json!({"window":wa,"steps":[{"op":"drag","ref":r,"to":drop}]}),
                )?;
                println!("  {}", t.lines().next().unwrap_or(""));
                want(
                    problems,
                    "a drag from a decorative child is judged as a press on Discard draft",
                    asks(&t) && t.contains("Discard draft"),
                );
            }
            None => crate::check::skip("drag from a decorative child: UI Automation shows no image inside Discard draft"),
        }
        let (o2, _) = call(&mut c, times, "drag: snapshot after", "snapshot", json!({"window":wa}))?;
        want(
            problems,
            "no drag pasted or discarded anything",
            !status(&o2, "Clip pasted") && !status(&o2, "Draft discarded") && !o2.contains("PASTED"),
        );
        Ok(())
    })();
    c.stop();
    r?;

    println!("\n== fourth review: a stop while a pattern is being acquired ==");
    let p3 = format!("{pipe_name}-slowpat");
    let delay = std::ffi::OsString::from("1500");
    let mut c = Client::start_env(
        exe,
        &["--pointer", "off", "--test-control", "--control-pipe", &p3, "--quiet-ms", "0"],
        &[("SKYCLIMB_TEST_PATTERN_DELAY_MS", delay.as_os_str())],
    )?;
    let r = (|| -> Result<(), String> {
        init(&mut c, false)?;
        let (t, _) = call(&mut c, times, "slow pattern: windows", "windows", json!({"filter":testwin::TITLE}))?;
        let wa = super::single_window(&t)?;
        let (o, _) = call(&mut c, times, "slow pattern: snapshot", "snapshot", json!({"window":wa}))?;
        let late = find_ref(&o, "button", Some("Show later"))?;
        let p = p3.clone();
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(600));
            pipe::send(&p, "stop")
        });
        let (t, _) = call(
            &mut c,
            times,
            "slow pattern: click Show later, stop at 600 ms",
            "act",
            json!({"window":wa,"ref":late,"op":"click"}),
        )?;
        let s = stopper.join().map_err(|_| "stopper panicked")??;
        println!("  stop: {s}; act: {}", t.lines().next().unwrap_or(""));
        let _ = crate::check::resume(&p3);
        thread::sleep(Duration::from_millis(700));
        let (o2, _) = call(&mut c, times, "slow pattern: snapshot after", "snapshot", json!({"window":wa}))?;
        want(
            problems,
            "a stop during pattern acquisition keeps the call from reaching the app",
            !o2.contains("button \"Late\"") && !t.starts_with("VERIFIED") && !t.starts_with("DISPATCHED"),
        );
        Ok(())
    })();
    c.stop();
    r?;

    println!("\n== fourth review: a launch past the call deadline ==");
    let p4 = format!("{pipe_name}-deadline");
    let (x, y) = super::spot(600);
    let at = std::ffi::OsString::from(format!("{x},{y}"));
    let limit = std::ffi::OsString::from("1500");
    let launch_delay = std::ffi::OsString::from("3000");
    let mut c = Client::start_env(
        exe,
        &["--pointer", "off", "--test-control", "--control-pipe", &p4, "--quiet-ms", "0"],
        &[
            ("SKYCLIMB_TEST_CALL_LIMIT_MS", limit.as_os_str()),
            ("SKYCLIMB_TEST_LAUNCH_DELAY_MS", launch_delay.as_os_str()),
            ("SKYCLIMB_TEST_CATALOG", at.as_os_str()),
        ],
    )?;
    const SLOW: &str = "skyclimb slow window";
    let slow_windows = || {
        win32::top_level_windows()
            .into_iter()
            .filter(|&h| win32::class_name(h) == testwin::MAIN_CLASS && win32::title(h) == SLOW)
            .collect::<Vec<_>>()
    };
    let r = (|| -> Result<(), String> {
        init(&mut c, false)?;
        thread::sleep(Duration::from_millis(300));
        let approvals = Approvals::start(&p4)?;
        let (t, _) = call(
            &mut c,
            times,
            "deadline: launch (asks: arguments)",
            "desk",
            json!({"op":"launch","app":SLOW}),
        )?;
        let id = approval_id(&t).unwrap_or_default();
        want(problems, "the test launch asks (it has arguments)", !id.is_empty());
        if id.is_empty() {
            println!("  {}", t.lines().next().unwrap_or(""));
            return Ok(());
        }
        approvals.approve(&p4, &id)?;
        let t0 = Instant::now();
        let (t, _) = call(
            &mut c,
            times,
            "deadline: launch, approved",
            "desk",
            json!({"op":"launch","app":SLOW,"approval":id}),
        )?;
        println!("  after {} ms: {}", t0.elapsed().as_millis(), t.lines().next().unwrap_or(""));
        want(
            problems,
            "a mutating call past its deadline says unknown delivery",
            t.contains("unknown delivery"),
        );
        thread::sleep(Duration::from_millis(3500));
        let left = slow_windows();
        want(problems, "the rest of a timed-out launch was cancelled", left.is_empty());
        Ok(())
    })();
    c.stop();
    // Whatever happened, nothing of ours stays open.
    for h in slow_windows() {
        let pid = win32::window_pid(h);
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output();
    }
    r
}

/// The fifth review's cases (R5-1, R5-3, R5-4), each engine on its own.
fn fifth(exe: &Path, pipe_name: &str, problems: &mut Vec<String>, times: &mut Vec<(String, Duration)>) -> Result<(), String> {
    let refused = |t: &str| t.to_lowercase().contains("refused");
    let asks = |t: &str| t.contains("NEEDS_APPROVAL");
    let status = |o: &str, s: &str| o.contains(&format!("text \"{s}\""));
    let locked = win32::session_locked();

    println!("\n== fifth review: a default Paste button, keys decided after focus ==");
    let p5 = format!("{pipe_name}-r5");
    let mut c = Client::start(
        exe,
        &["--pointer", "off", "--test-control", "--control-pipe", &p5, "--quiet-ms", "0"],
    )?;
    let r = (|| -> Result<(), String> {
        init(&mut c, false)?;
        thread::sleep(Duration::from_millis(300));
        let (t, _) = call(&mut c, times, "r5: windows", "windows", json!({"filter":testwin::TITLE}))?;
        let wa = super::single_window(&t)?;
        let (o, _) = call(&mut c, times, "r5: snapshot", "snapshot", json!({"window":wa}))?;
        // R5-3: a dialog with an edit and a default Paste button.
        let clip = find_ref(&o, "button", Some("Clipboard"))?;
        let (t, _) = call(
            &mut c,
            times,
            "r5: click Clipboard",
            "act",
            json!({"window":wa,"ref":clip,"op":"click"}),
        )?;
        want(problems, "Clipboard opens its dialog without a question", !asks(&t));
        thread::sleep(Duration::from_millis(300));
        let (dlg, _) = call(&mut c, times, "r5: snapshot with Clipboard", "snapshot", json!({"window":wa}))?;
        let text = dialog_lines(&dlg, "Clipboard")
            .into_iter()
            .find_map(|l| {
                let (r, rest) = l.trim_start().split_once(' ')?;
                rest.starts_with("edit \"Text:\"").then(|| r.to_string())
            })
            .ok_or("no Text field in the Clipboard dialog")?;
        // Enter beside a default Paste button is judged as a paste: a question at the strict level,
        // never a refusal. Bypass sends it (`bypass_holds_nothing_back`).
        let r = pipe::send(&p5, "approvals strict")?;
        want(problems, "r5: the level is set to strict", r.contains("approvals strict"));
        let (t, _) = call(
            &mut c,
            times,
            "r5: press enter in Text (default Paste)",
            "act",
            json!({"window":wa,"ref":text,"op":"press","value":"enter"}),
        )?;
        println!("  {}", t.lines().next().unwrap_or(""));
        want(
            problems,
            "enter beside a default Paste button asks at the strict level",
            asks(&t) && !refused(&t),
        );
        let (t, _) = call(
            &mut c,
            times,
            "r5: type a newline into Text",
            "act",
            json!({"window":wa,"ref":text,"op":"type","value":"x\n"}),
        )?;
        want(
            problems,
            "a typed newline beside a default Paste button is held back at the strict level",
            asks(&t) || refused(&t),
        );
        let (t, _) = call(
            &mut c,
            times,
            "r5: press enter on the window (Paste dialog open)",
            "batch",
            json!({"window":wa,"steps":[{"op":"press","value":"enter"}]}),
        )?;
        want(
            problems,
            "a window-level enter with the Paste dialog open asks at the strict level",
            asks(&t) && !refused(&t),
        );
        let r = pipe::send(&p5, "approvals ask")?;
        want(problems, "r5: the level is set back to ask", r.contains("approvals ask"));
        let cancel = dialog_button(&dlg, "Clipboard", Some("Cancel"))?;
        let (t, _) = call(
            &mut c,
            times,
            "r5: click Cancel in Clipboard",
            "act",
            json!({"window":wa,"ref":cancel,"op":"click"}),
        )?;
        want(problems, "Cancel closes Clipboard", !asks(&t));
        thread::sleep(Duration::from_millis(200));
        let (o2, _) = call(&mut c, times, "r5: snapshot after Clipboard", "snapshot", json!({"window":wa}))?;
        want(
            problems,
            "nothing was pasted",
            !status(&o2, "Pasted SENTINEL") && !o2.contains("SENTINEL"),
        );

        // R5-1: a button that renames itself on focus, and an edit whose focus adds a default Send.
        let next = find_ref(&o2, "button", Some("Next"))?;
        let (t, _) = call(
            &mut c,
            times,
            "r5: press enter on Next",
            "act",
            json!({"window":wa,"ref":next,"op":"press","value":"enter"}),
        )?;
        println!("  {}", t.lines().next().unwrap_or(""));
        let reply = find_ref(&o2, "edit", Some("Reply:"))?;
        let (t2, _) = call(
            &mut c,
            times,
            "r5: press enter in Reply",
            "act",
            json!({"window":wa,"ref":reply,"op":"press","value":"enter"}),
        )?;
        println!("  {}", t2.lines().next().unwrap_or(""));
        let (o3, _) = call(&mut c, times, "r5: snapshot after the keys", "snapshot", json!({"window":wa}))?;
        want(
            problems,
            "neither the renamed button nor the added Send reply was pressed",
            !status(&o3, "Account deleted") && !status(&o3, "Reply sent"),
        );
        if locked {
            crate::check::skip("the focus cases: the session is locked, so nothing is focused and no key is sent");
            want(
                problems,
                "keys ask or refuse cleanly while locked",
                (asks(&t) || refused(&t) || t.contains("locked")) && (asks(&t2) || refused(&t2) || t2.contains("locked")),
            );
        } else if t.contains("in front") || t.contains("foreground") {
            crate::check::skip("the focus cases: Windows kept another window in front");
        } else {
            want(
                problems,
                "enter on a button that became Delete account on focus asks about Delete account",
                asks(&t) && t.contains("Delete account"),
            );
            want(
                problems,
                "enter in a field whose focus added a default Send reply asks about it",
                asks(&t2),
            );
        }
        Ok(())
    })();
    c.stop();
    r?;

    println!("\n== fifth review: a stop while a packaged app's activation manager is acquired ==");
    let p6 = format!("{pipe_name}-packaged");
    let on = std::ffi::OsString::from("0,0");
    let delay = std::ffi::OsString::from("1500");
    let mut c = Client::start_env(
        exe,
        &["--pointer", "off", "--test-control", "--control-pipe", &p6, "--quiet-ms", "0"],
        &[
            ("SKYCLIMB_TEST_CATALOG", on.as_os_str()),
            ("SKYCLIMB_TEST_MANAGER_DELAY_MS", delay.as_os_str()),
        ],
    )?;
    let r = (|| -> Result<(), String> {
        init(&mut c, false)?;
        thread::sleep(Duration::from_millis(300));
        let approvals = Approvals::start(&p6)?;
        const PROBE: &str = "skyclimb packaged probe";
        let launch = |c: &mut Client, times: &mut Vec<(String, Duration)>, label: &str, id: Option<&str>| {
            let args = match id {
                Some(id) => json!({"op":"launch","app":PROBE,"approval":id}),
                None => json!({"op":"launch","app":PROBE}),
            };
            let p = p6.clone();
            let stopper = thread::spawn(move || {
                thread::sleep(Duration::from_millis(500));
                pipe::send(&p, "stop")
            });
            let r = call(c, times, label, "desk", args);
            let s = stopper.join().map_err(|_| "stopper panicked".to_string()).and_then(|r| r);
            let _ = crate::check::resume(&p6);
            r.map(|(t, _)| (t, s))
        };
        let (mut t, mut s) = launch(&mut c, times, "packaged: launch, stop at 500 ms", None)?;
        if let Some(id) = approval_id(&t) {
            approvals.approve(&p6, &id)?;
            (t, s) = launch(&mut c, times, "packaged: launch, approved, stop at 500 ms", Some(&id))?;
        }
        println!("  stop: {s:?}; launch: {}", t.lines().next().unwrap_or(""));
        want(
            problems,
            "a stop while the activation manager is acquired starts nothing (no activation is attempted)",
            t.to_lowercase().contains("stop") && !t.contains("0x8") && !t.starts_with("launched"),
        );
        Ok(())
    })();
    c.stop();
    r?;

    // R6-3: a failed comparison while the form and dialog context is read makes the context
    // unknown, so Enter in a field asks instead of being judged on a partial chain.
    println!("\n== sixth review: a context read whose ancestor comparison fails ==");
    let p7 = format!("{pipe_name}-r6ctx");
    let fail = std::ffi::OsString::from("1");
    let mut c = Client::start_env(
        exe,
        &["--pointer", "off", "--test-control", "--control-pipe", &p7, "--quiet-ms", "0"],
        &[("SKYCLIMB_TEST_FAIL_CONTEXT_COMPARE", fail.as_os_str())],
    )?;
    let r = (|| -> Result<(), String> {
        init(&mut c, false)?;
        let (t, _) = call(&mut c, times, "r6: windows", "windows", json!({"filter":testwin::TITLE}))?;
        let wa = super::single_window(&t)?;
        let (o, _) = call(&mut c, times, "r6: snapshot", "snapshot", json!({"window":wa}))?;
        let search = find_ref(&o, "edit", Some("Search:"))?;
        let (t, _) = call(
            &mut c,
            times,
            "r6: press enter in Search with the comparison failing",
            "act",
            json!({"window":wa,"ref":search,"op":"press","value":"enter"}),
        )?;
        println!("  {}", t.lines().next().unwrap_or(""));
        want(
            problems,
            // Enter in this search field runs without a question when its context is read (checked
            // above), and no paste command shares its form, so the question is the unknown-context
            // answer.
            "a failed ancestor comparison makes enter in a search field ask",
            asks(&t) && !refused(&t),
        );
        Ok(())
    })();
    c.stop();
    r
}
