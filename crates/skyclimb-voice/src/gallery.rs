//! The voice gallery: neural voices that can be installed from the settings window, each from
//! its official release (k2-fsa's sherpa-onnx releases on GitHub, gradium's Phonon repositories
//! on Hugging Face at a pinned revision). Every download has a pinned size and SHA-256 and is
//! checked before anything is unpacked. Downloads resume after a cancel or a lost connection.
//! Nothing is fetched until the user presses Install.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;
use skyclimb_speak::neural::manifest::{self, Manifest, safe_relative};

/// The installable voices, best first. Generated from the official release listings (sizes and
/// digests as published there; the Phonon ones from the pinned revisions).
const CATALOG: &str = include_str!("voice_catalog.json");

#[derive(Debug, Clone, PartialEq)]
pub struct Download {
    pub url: String,
    pub bytes: u64,
    pub sha256: String,
    /// "archive" (a .tar.bz2 to unpack) or "file" (kept as `save_as`).
    pub archive: bool,
    pub save_as: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Family {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub downloads: Vec<Download>,
    /// Installed file name to path inside the archive (below its top folder).
    pub take: BTreeMap<String, String>,
    /// `model.json` without its `files` (filled in from what was unpacked).
    pub manifest: Value,
}

impl Family {
    pub fn download_bytes(&self) -> u64 {
        self.downloads.iter().map(|d| d.bytes).sum()
    }
}

pub fn catalog() -> Vec<Family> {
    let v: Value = serde_json::from_str(CATALOG).unwrap_or(Value::Null);
    let s = |x: &Value, k: &str| x[k].as_str().unwrap_or_default().to_string();
    v.as_array()
        .into_iter()
        .flatten()
        .map(|f| Family {
            id: s(f, "id"),
            title: s(f, "title"),
            summary: s(f, "summary"),
            downloads: f["downloads"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|d| Download {
                    url: s(d, "url"),
                    bytes: d["bytes"].as_u64().unwrap_or(0),
                    sha256: s(d, "sha256").to_ascii_lowercase(),
                    archive: d["kind"] == "archive",
                    save_as: d["save_as"].as_str().map(String::from),
                })
                .collect(),
            take: f["take"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect(),
            manifest: f["manifest"].clone(),
        })
        .collect()
}

pub fn family(id: &str) -> Option<Family> {
    catalog().into_iter().find(|f| f.id == id)
}

/// Where downloads wait until they are complete and checked.
pub fn downloads_dir(root: &Path) -> PathBuf {
    root.join(".downloads")
}

/// Installed voices under `root` (folders with a readable model.json).
pub fn installed(root: &Path) -> Vec<(PathBuf, Manifest)> {
    manifest::installed(root)
}

pub fn is_installed(root: &Path, id: &str) -> bool {
    Manifest::read(&root.join(id)).is_ok()
}

/// Bytes already downloaded for a family (for "resumes at 40 of 85 MB").
pub fn partial_bytes(root: &Path, id: &str) -> u64 {
    let dir = downloads_dir(root).join(id);
    fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

fn file_name(d: &Download) -> Result<String, String> {
    let name = match &d.save_as {
        Some(s) => s.replace('/', "__"),
        None => d.url.rsplit('/').next().unwrap_or_default().to_string(),
    };
    if name.is_empty() || name.contains(['\\', ':']) || name.starts_with('.') {
        return Err(format!("bad download name for {}", d.url));
    }
    Ok(name)
}

/// Why an install stopped.
#[derive(Debug, PartialEq)]
pub enum Stop {
    Cancelled,
    Failed(String),
}

impl From<String> for Stop {
    fn from(s: String) -> Self {
        Stop::Failed(s)
    }
}

/// Downloads (resuming), checks, unpacks and installs `fam` into `root/<id>`. `progress` gets
/// the done fraction and a short line. A cancel keeps the partial downloads for next time.
pub fn install(fam: &Family, root: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(f32, String)) -> Result<PathBuf, Stop> {
    let dl = downloads_dir(root).join(&fam.id);
    fs::create_dir_all(&dl).map_err(|e| format!("{}: {e}", dl.display()))?;
    let total = fam.download_bytes().max(1);
    let mut before = 0u64;
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(30))
        .build();
    for d in &fam.downloads {
        let path = dl.join(file_name(d)?);
        let base = before;
        fetch(&agent, d, &path, cancel, &mut |got| {
            let done = base + got;
            progress(
                0.9 * done as f32 / total as f32,
                format!("{} of {} MB", done / 1_000_000, total.div_ceil(1_000_000)),
            );
        })?;
        before += d.bytes;
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Stop::Cancelled);
    }
    progress(0.92, "Unpacking".into());
    let stage = dl.join("stage");
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|e| format!("{}: {e}", stage.display()))?;
    unpack(fam, &dl, &stage)?;
    let mut m = fam.manifest.clone();
    m["files"] = Value::Array(Vec::new());
    let text = serde_json::to_string_pretty(&m).map_err(|e| e.to_string())?;
    fs::write(stage.join(manifest::FILE), text).map_err(|e| e.to_string())?;
    manifest::stamp(&stage)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(Stop::Cancelled);
    }
    progress(0.96, "Installing".into());
    let dest = manifest::install(&stage, root)?;
    let _ = fs::remove_dir_all(&dl);
    progress(1.0, "Installed".into());
    Ok(dest)
}

/// One pinned file into `path`, resuming a `.part` left from before. Checks size and SHA-256.
fn fetch(agent: &ureq::Agent, d: &Download, path: &Path, cancel: &AtomicBool, on: &mut dyn FnMut(u64)) -> Result<(), Stop> {
    if fs::metadata(path).is_ok_and(|m| m.len() == d.bytes) && manifest::sha256_file(path).is_ok_and(|h| h == d.sha256) {
        on(d.bytes);
        return Ok(());
    }
    let part = path.with_extension("part");
    let mut have = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if have > d.bytes {
        let _ = fs::remove_file(&part);
        have = 0;
    }
    if have < d.bytes {
        let mut req = agent.get(&d.url);
        if have > 0 {
            req = req.set("Range", &format!("bytes={have}-"));
        }
        let resp = req.call().map_err(|e| format!("could not download {}: {e}", short_url(&d.url)))?;
        let resumed = have > 0 && resp.status() == 206;
        if !resumed {
            have = 0;
        }
        let mut out = OpenOptions::new()
            .create(true)
            .write(true)
            .append(resumed)
            .truncate(!resumed)
            .open(&part)
            .map_err(|e| format!("{}: {e}", part.display()))?;
        let mut reader = resp.into_reader();
        let mut buf = vec![0u8; 1 << 16];
        let mut last = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Stop::Cancelled);
            }
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("the download stopped: {e}. Press Install to resume"))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(|e| format!("{}: {e}", part.display()))?;
            have += n as u64;
            if have > d.bytes {
                break;
            }
            if have - last >= 1 << 18 {
                last = have;
                on(have);
            }
        }
        out.flush().map_err(|e| e.to_string())?;
    }
    on(have);
    if have != d.bytes {
        if have > d.bytes {
            let _ = fs::remove_file(&part);
        }
        return Err(Stop::Failed(format!(
            "the download stopped at {} of {} MB. Press Install to resume",
            have / 1_000_000,
            d.bytes.div_ceil(1_000_000)
        )));
    }
    let h = manifest::sha256_file(&part)?;
    if h != d.sha256 {
        let _ = fs::remove_file(&part);
        return Err(Stop::Failed(format!(
            "{} did not match its pinned SHA-256 and was deleted",
            short_url(&d.url)
        )));
    }
    fs::rename(&part, path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(())
}

fn short_url(u: &str) -> &str {
    u.rsplit('/').next().unwrap_or(u)
}

/// Puts the family's files into `stage`: the wanted members of each checked archive and each
/// single file under its `save_as` name. Nothing else in an archive is written.
fn unpack(fam: &Family, dl: &Path, stage: &Path) -> Result<(), String> {
    // Archive path (below the top folder) to installed name.
    let wanted: BTreeMap<&str, &str> = fam.take.iter().map(|(k, v)| (v.as_str(), k.as_str())).collect();
    let mut found: Vec<&str> = Vec::new();
    for d in &fam.downloads {
        let src = dl.join(file_name(d)?);
        if d.archive {
            let f = File::open(&src).map_err(|e| format!("{}: {e}", src.display()))?;
            let mut ar = tar::Archive::new(bzip2::read::BzDecoder::new(std::io::BufReader::new(f)));
            for e in ar.entries().map_err(|e| e.to_string())? {
                let mut e = e.map_err(|e| e.to_string())?;
                if !e.header().entry_type().is_file() {
                    continue;
                }
                let p = e.path().map_err(|e| e.to_string())?.to_string_lossy().replace('\\', "/");
                let rel = p.split_once('/').map_or(p.as_str(), |(_, r)| r);
                let Some(name) = wanted.get(rel) else { continue };
                let to = stage.join(safe_relative(name)?);
                if let Some(parent) = to.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let mut out = File::create(&to).map_err(|e| format!("{}: {e}", to.display()))?;
                std::io::copy(&mut e, &mut out).map_err(|e| format!("{}: {e}", to.display()))?;
                found.push(name);
            }
        } else {
            let name = d.save_as.clone().unwrap_or_else(|| short_url(&d.url).to_string());
            let to = stage.join(safe_relative(&name)?);
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::copy(&src, &to).map_err(|e| format!("{}: {e}", to.display()))?;
        }
    }
    for name in fam.take.keys() {
        if !found.contains(&name.as_str()) {
            return Err(format!("{name} was not in the download"));
        }
    }
    Ok(())
}

/// Deletes an installed voice (and any partial download of it).
pub fn remove(root: &Path, id: &str) -> Result<(), String> {
    safe_relative(id)?;
    if id.contains('/') || id.starts_with('.') {
        return Err(format!("bad voice name {id:?}"));
    }
    let _ = fs::remove_dir_all(downloads_dir(root).join(id));
    let dir = root.join(id);
    if !dir.exists() {
        return Ok(());
    }
    let old = root.join(format!(".{id}.removing"));
    let _ = fs::remove_dir_all(&old);
    fs::rename(&dir, &old).map_err(|e| format!("could not remove {id}: {e} (is it speaking now?)"))?;
    fs::remove_dir_all(&old).map_err(|e| format!("could not remove {id}: {e}"))
}

/// The cost line the gallery shows: memory while speaking, first sound, download size.
pub fn cost_line(fam: &Family) -> String {
    let mb = fam.download_bytes().div_ceil(1_000_000);
    match crate::host::family_cost(&fam.id) {
        Some(c) => format!("{}, {mb} MB download.", cap_first(c)),
        None => format!("{mb} MB download."),
    }
}

fn cap_first(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalogue_is_pinned_and_complete() {
        let c = catalog();
        assert!(c.len() >= 8, "{}", c.len());
        assert_eq!(c[0].id, "phonon-31m-en");
        for f in &c {
            assert!(!f.title.is_empty() && !f.summary.is_empty(), "{}", f.id);
            for d in &f.downloads {
                assert!(
                    d.url.starts_with("https://github.com/k2-fsa/sherpa-onnx/releases/download/")
                        || d.url.starts_with("https://huggingface.co/gradium/"),
                    "{}",
                    d.url
                );
                if d.url.contains("huggingface.co") {
                    assert!(d.url.contains("/resolve/") && !d.url.contains("/resolve/main/"), "{}", d.url);
                }
                assert_eq!(d.sha256.len(), 64, "{}", d.url);
                assert!(d.bytes > 0);
                file_name(d).unwrap();
            }
            // The manifest is complete apart from the files the install fills in.
            let mut m = f.manifest.clone();
            m["files"] = Value::Array(Vec::new());
            let parsed: Manifest = serde_json::from_value(m).unwrap();
            assert_eq!(parsed.name, f.id);
            for name in f.take.keys() {
                safe_relative(name).unwrap();
            }
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("skyclimb-gallery-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// Unpacking takes only the listed members and refuses an archive missing one.
    #[test]
    fn unpacking_takes_only_listed_files() {
        let d = tmp("unpack");
        let arc = d.join("a.tar.bz2");
        {
            let f = File::create(&arc).unwrap();
            let mut b = tar::Builder::new(bzip2::write::BzEncoder::new(f, bzip2::Compression::fast()));
            for (p, data) in [("top/model.onnx", &b"m"[..]), ("top/tokens.txt", b"t"), ("top/extra.exe", b"x")] {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                b.append_data(&mut h, p, data).unwrap();
            }
            b.into_inner().unwrap().finish().unwrap();
        }
        let mut fam = Family {
            id: "t".into(),
            title: "T".into(),
            summary: "s".into(),
            downloads: vec![Download {
                url: "https://example.invalid/a.tar.bz2".into(),
                bytes: 1,
                sha256: "0".repeat(64),
                archive: true,
                save_as: None,
            }],
            take: [("model.onnx", "model.onnx"), ("tokens.txt", "tokens.txt")]
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            manifest: Value::Null,
        };
        let stage = d.join("stage");
        fs::create_dir_all(&stage).unwrap();
        unpack(&fam, &d, &stage).unwrap();
        assert!(stage.join("model.onnx").is_file() && stage.join("tokens.txt").is_file());
        assert!(!stage.join("extra.exe").exists());
        fam.take.insert("voices.bin".into(), "voices.bin".into());
        assert!(unpack(&fam, &d, &stage).unwrap_err().contains("voices.bin"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn remove_refuses_paths_outside_the_folder() {
        let root = tmp("remove");
        fs::create_dir_all(root.join("v1")).unwrap();
        assert!(remove(&root, "../x").is_err());
        assert!(remove(&root, ".downloads").is_err());
        remove(&root, "v1").unwrap();
        assert!(!root.join("v1").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cost_lines_read_plainly() {
        let f = family("supertonic-2-int8").unwrap();
        assert_eq!(
            cost_line(&f),
            "About 91 MB while speaking, first sound about 130 ms, 85 MB download."
        );
    }
}
