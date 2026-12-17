//! `runs/<timestamp>.jsonl`: one JSON object per measured operation. Timings in microseconds.
//! Only metadata and timings are written, never outline text or window titles.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::PathBuf;

pub enum V<'a> {
    S(&'a str),
    U(u64),
    B(bool),
    Null,
}

pub struct RunLog {
    out: BufWriter<File>,
    pub path: PathBuf,
}

fn esc(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

impl RunLog {
    pub fn create(stamp: &str) -> std::io::Result<RunLog> {
        fs::create_dir_all("runs")?;
        let path = PathBuf::from("runs").join(format!("{stamp}.jsonl"));
        Ok(RunLog {
            out: BufWriter::new(File::create(&path)?),
            path,
        })
    }

    pub fn record(&mut self, fields: &[(&str, V)]) {
        let mut line = String::with_capacity(256);
        line.push('{');
        for (i, (k, v)) in fields.iter().enumerate() {
            if i > 0 {
                line.push(',');
            }
            esc(k, &mut line);
            line.push(':');
            match v {
                V::S(s) => esc(s, &mut line),
                V::U(x) => line.push_str(&x.to_string()),
                V::B(b) => line.push_str(if *b { "true" } else { "false" }),
                V::Null => line.push_str("null"),
            }
        }
        line.push_str("}\n");
        let _ = self.out.write_all(line.as_bytes());
    }

    pub fn flush(&mut self) {
        let _ = self.out.flush();
    }
}
