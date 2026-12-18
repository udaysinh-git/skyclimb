#![deny(unsafe_code)]
use serde::Serialize;
use skyclimb_winops::*;
use std::env;
type Result<T> = std::result::Result<T, String>;
fn parse<T: serde::de::DeserializeOwned>(s: &str) -> Result<T> {
    serde_json::from_value(serde_json::Value::String(s.to_lowercase().replace('-', "_"))).map_err(|e| e.to_string())
}
fn id(q: &str) -> Result<Hwnd> {
    let r = resolve(q);
    let v = r.value;
    if v.is_empty() {
        return Err(format!("{q}: {:?}", r.status));
    }
    if v.get(1).is_some_and(|w| v[0].score - w.score < 6) {
        return Err(format!("ambiguous window {q}, use resolve or an ordinal"));
    }
    Ok(v[0].hwnd)
}
fn target(s: &str) -> Result<Target> {
    match s {
        "next" => Ok(Target::Next),
        "previous" | "prev" => Ok(Target::Previous),
        _ => {
            if let Some((x, y)) = s.split_once(',') {
                Ok(Target::Point(
                    x.parse().map_err(|_| "invalid x")?,
                    y.parse().map_err(|_| "invalid y")?,
                ))
            } else {
                s.parse()
                    .map(Target::Index)
                    .map_err(|_| "expected next, previous, index or x,y".into())
            }
        }
    }
}
fn output<T: Serialize>(json: bool, r: Report<T>, print: impl FnOnce(&T)) -> Result<bool> {
    if json {
        println!("{}", serde_json::to_string(&r).map_err(|e| e.to_string())?)
    } else {
        print(&r.value);
        if let Status::Ambiguous(v) = &r.status {
            for a in v {
                println!("{} {} {:?}", a.score, a.name, a.source)
            }
            println!("Ambiguous {}us", r.elapsed_us)
        } else {
            println!("{:?} {}us", r.status, r.elapsed_us)
        }
    }
    Ok(matches!(r.status, Status::Done | Status::NoChange))
}
fn run(args: &[String], json: bool) -> Result<bool> {
    let Some((cmd, a)) = args.split_first() else {
        return Err("expected a command".into());
    };
    const USAGE: &str = concat!(
        "usage: list | monitors | resolve QUERY | apps [FILTER] | launch NAME | ",
        "snap QUERY ZONE | tile LAYOUT QUERY... | state QUERY STATE | move QUERY TARGET | ",
        "focus QUERY | close QUERY | selftest | testwindow --title X [--json]"
    );
    let action = match cmd.as_str() {
        "list" | "resolve" => {
            return output(json, if cmd == "list" { list_windows() } else { resolve(&a.join(" ")) }, |v| {
                for w in v {
                    let f = w.frame;
                    println!(
                        "{} {} {} {} m{} {:?} {},{} {}x{} {} {}",
                        if w.is_foreground { "*" } else { "-" },
                        w.score,
                        w.hwnd,
                        w.pid,
                        w.monitor,
                        w.state,
                        f.left,
                        f.top,
                        f.width(),
                        f.height(),
                        w.process,
                        w.title.replace(['\r', '\n'], " ")
                    )
                }
            });
        }
        "monitors" => {
            return output(json, monitors(), |v| {
                for m in v {
                    println!("{} {}dpi {:?} work {:?}", m.index, m.dpi, m.bounds, m.work)
                }
            });
        }
        "apps" => {
            let mut r = list_apps();
            if !a.is_empty() {
                let filter = a.join(" ").to_lowercase();
                std::sync::Arc::make_mut(&mut r.value)
                    .apps
                    .retain(|a| a.name.to_lowercase().contains(&filter))
            }
            return output(json, r, |i| {
                for app in &i.apps {
                    println!("{} {:?} {}", app.name, app.source, app.target)
                }
                println!("{} apps, built in {}us", i.apps.len(), i.build_us);
                for w in &i.warnings {
                    eprintln!("{w}")
                }
            });
        }
        "launch" if !a.is_empty() => {
            return output(json, launch(&a.join(" ")), |v| {
                if let Some(app) = v {
                    println!("{}", app.name)
                }
            });
        }
        "focus" if !a.is_empty() => focus(id(&a.join(" "))?),
        "close" if !a.is_empty() => return output(json, close(id(&a.join(" "))?), |gone| println!("closed={gone}")),
        "snap" | "move" | "state" if a.len() >= 2 => {
            let (param, q) = a.split_last().unwrap();
            let w = id(&q.join(" "))?;
            match cmd.as_str() {
                "snap" => snap(w, parse(param)?),
                "move" => move_to_monitor(w, target(param)?),
                _ => set_state(w, parse(param)?),
            }
        }
        "tile" if a.len() >= 3 => tile(&a[1..].iter().map(|q| id(q)).collect::<Result<Vec<_>>>()?, parse(&a[0])?),
        "selftest" => {
            return output(json, selftest(), |v| {
                for c in v {
                    println!("{} {} {}us", c.action, c.result, c.elapsed_us)
                }
            });
        }
        "testwindow" if a.len() == 2 && a[0] == "--title" => {
            testwindow(&a[1])?;
            return Ok(true);
        }
        _ => return Err(USAGE.into()),
    };
    output(json, action, |_| {})
}
fn main() -> std::process::ExitCode {
    let mut args: Vec<_> = env::args().skip(1).collect();
    let json = args.iter().any(|a| a == "--json");
    args.retain(|a| a != "--json");
    match run(&args, json) {
        Ok(true) => return std::process::ExitCode::SUCCESS,
        Ok(false) => (),
        Err(error) => {
            if json {
                println!("{}", serde_json::json!({"error":error}))
            } else {
                eprintln!("{error}")
            }
        }
    }
    std::process::ExitCode::FAILURE
}
