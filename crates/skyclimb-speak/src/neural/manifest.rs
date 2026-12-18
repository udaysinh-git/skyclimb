//! `model.json`: what a neural voice folder holds and how to load it.
//!
//! ```json
//! {
//!   "name": "piper-en_US-lessac-medium-int8",
//!   "engine": "vits",
//!   "sample_rate": 22050,
//!   "licence": "MIT (Piper); dataset licence: Lessac Blizzard 2013",
//!   "roles": { "model": "en_US-lessac-medium.onnx", "tokens": "tokens.txt", "lexicon": "lexicon-en-us.txt" },
//!   "files": [ { "path": "en_US-lessac-medium.onnx", "bytes": 3672268, "sha256": "..." } ],
//!   "voices": [ { "id": "lessac", "sid": 0, "gender": "female", "accent": "en-US" } ]
//! }
//! ```
//!
//! Every file the voice needs is listed in `files` with its size and SHA-256. `roles` maps the
//! sherpa-onnx config field to a file. Paths are relative to the folder and may not leave it.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Component, Path, PathBuf},
};

pub const FILE: &str = "model.json";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Vits,
    Matcha,
    Kokoro,
    Kitten,
    Zipvoice,
    Pocket,
    Supertonic,
    /// Phonon 31M through the `ptts` crate (GGUF weights, voice embedding files).
    Phonon,
}
impl Kind {
    /// Roles that must be present. Others (lexicon, dict_dir, reference audio) are optional.
    pub fn required(self) -> &'static [&'static str] {
        match self {
            Kind::Vits => &["model", "tokens"],
            Kind::Matcha => &["acoustic_model", "vocoder", "tokens"],
            Kind::Kokoro | Kind::Kitten => &["model", "voices", "tokens"],
            Kind::Zipvoice => &["encoder", "decoder", "vocoder", "tokens"],
            Kind::Pocket => &[
                "lm_flow",
                "lm_main",
                "encoder",
                "decoder",
                "text_conditioner",
                "vocab_json",
                "token_scores_json",
            ],
            Kind::Supertonic => &[
                "duration_predictor",
                "text_encoder",
                "vector_estimator",
                "vocoder",
                "tts_json",
                "unicode_indexer",
                "voice_style",
            ],
            Kind::Phonon => &["config", "tokenizer", "weights"],
        }
    }
    /// The model reads text through a word lexicon, which silently drops unknown words.
    pub fn uses_lexicon(self) -> bool {
        matches!(self, Kind::Vits | Kind::Matcha | Kind::Kokoro | Kind::Kitten | Kind::Zipvoice)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct VoiceEntry {
    pub id: String,
    /// Speaker index inside the model.
    #[serde(default)]
    pub sid: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gender: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    /// Reference recording for voice-cloning models (Pocket), relative to the folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

/// Generation settings that differ between models.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Tuning {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_steps: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silence_scale: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise_scale: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise_scale_w: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_scale: Option<f32>,
    /// Let sherpa-onnx read the lexicon itself instead of this crate's front end (g2p.rs). Costs
    /// about 55 MB more private memory for the English lexicon and drops unknown words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sherpa_lexicon: Option<bool>,
    /// Passed to sherpa-onnx as `GenerationConfig::extra`, for example `{"lang": "en"}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<std::collections::HashMap<String, serde_json::Value>>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Manifest {
    pub name: String,
    pub engine: Kind,
    pub sample_rate: u32,
    pub licence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub roles: BTreeMap<String, String>,
    pub files: Vec<FileEntry>,
    pub voices: Vec<VoiceEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_voice: Option<String>,
    #[serde(default)]
    pub tuning: Tuning,
}

/// Rejects absolute paths, drive prefixes and `..`, so a manifest cannot point outside its folder.
pub fn safe_relative(p: &str) -> Result<PathBuf, String> {
    let path = Path::new(p);
    if p.is_empty() || p.contains(':') || path.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(format!("unsafe path in manifest: {p:?}"));
    }
    Ok(path.to_path_buf())
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let m: Manifest = serde_json::from_str(text).map_err(|e| format!("{FILE}: {e}"))?;
        m.check()?;
        Ok(m)
    }
    pub fn read(dir: &Path) -> Result<Self, String> {
        let p = dir.join(FILE);
        let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        Self::parse(&text)
    }
    /// Structure only: required roles, safe paths, every role and reference listed in `files`.
    pub fn check(&self) -> Result<(), String> {
        if self.name.is_empty() || self.name.contains(['/', '\\', ':']) || self.name.starts_with('.') {
            return Err(format!("bad voice name {:?}", self.name));
        }
        if !(8000..=96000).contains(&self.sample_rate) {
            return Err(format!("bad sample rate {}", self.sample_rate));
        }
        for r in self.engine.required() {
            if !self.roles.contains_key(*r) {
                return Err(format!("{:?} model needs the {r} file", self.engine));
            }
        }
        for f in &self.files {
            safe_relative(&f.path)?;
            if f.sha256.len() != 64 || !f.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("{}: bad sha256", f.path));
            }
        }
        let listed = |p: &str| self.files.iter().any(|f| f.path == p);
        for (role, p) in &self.roles {
            safe_relative(p)?;
            if role != "dict_dir" && !listed(p) {
                return Err(format!("{role} file {p} is not listed in files"));
            }
        }
        if self.voices.is_empty() {
            return Err("no voices".into());
        }
        for v in &self.voices {
            if let Some(r) = &v.reference
                && !listed(r)
            {
                return Err(format!("reference {r} is not listed in files"));
            }
        }
        Ok(())
    }
    /// Checks every file's size, and with `hashes` its SHA-256 too.
    pub fn verify(&self, dir: &Path, hashes: bool) -> Result<(), String> {
        for f in &self.files {
            let p = dir.join(safe_relative(&f.path)?);
            let len = std::fs::metadata(&p).map_err(|e| format!("{}: {e}", p.display()))?.len();
            if len != f.bytes {
                return Err(format!("{}: {len} bytes, manifest says {}", f.path, f.bytes));
            }
            if hashes {
                let h = sha256_file(&p)?;
                if !h.eq_ignore_ascii_case(&f.sha256) {
                    return Err(format!("{}: sha256 mismatch", f.path));
                }
            }
        }
        Ok(())
    }
    /// A voice by id, name or speaker number; the default voice when `id` is None.
    pub fn voice(&self, id: Option<&str>) -> Result<&VoiceEntry, String> {
        let want = id.or(self.default_voice.as_deref());
        match want {
            None => Ok(&self.voices[0]),
            Some(w) => self
                .voices
                .iter()
                .find(|v| {
                    v.id.eq_ignore_ascii_case(w)
                        || v.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(w))
                        || w.parse::<i32>().is_ok_and(|n| n == v.sid)
                })
                .ok_or_else(|| format!("voice {w:?} not in {}", self.name)),
        }
    }
    pub fn role(&self, dir: &Path, role: &str) -> Option<String> {
        self.roles.get(role).map(|p| dir.join(p).to_string_lossy().into_owned())
    }
    /// External weight files present: ONNX Runtime must be told their folder.
    pub fn has_external_weights(&self) -> bool {
        self.files
            .iter()
            .any(|f| f.path.ends_with(".weights") || f.path.ends_with(".onnx.data"))
    }
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.bytes).sum()
    }
}

/// `%LOCALAPPDATA%\skyclimb\voice`.
pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("skyclimb")
        .join("voice")
}

/// Installed neural voices live in `%LOCALAPPDATA%\skyclimb\voice\tts\<name>`.
pub fn voice_root() -> PathBuf {
    data_dir().join("tts")
}

/// Installed voices with a readable manifest (sizes are not checked here).
pub fn installed(root: &Path) -> Vec<(PathBuf, Manifest)> {
    let mut out: Vec<(PathBuf, Manifest)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
        .filter_map(|p| Manifest::read(&p).ok().map(|m| (p, m)))
        .collect();
    out.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    out
}

/// A model directory given on the command line: a folder with model.json, or the name of an
/// installed voice.
pub fn resolve(model: &Path) -> PathBuf {
    if model.join(FILE).is_file() {
        return model.to_path_buf();
    }
    let installed = voice_root().join(model);
    if installed.join(FILE).is_file() {
        installed
    } else {
        model.to_path_buf()
    }
}

/// Fills in sizes and hashes for every file in `files` (adding role and reference files that
/// are missing) and rewrites model.json. For packaging a voice.
pub fn stamp(dir: &Path) -> Result<Manifest, String> {
    let p = dir.join(FILE);
    let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let mut m: Manifest = serde_json::from_str(&text).map_err(|e| format!("{FILE}: {e}"))?;
    let mut paths: Vec<String> = m.files.iter().map(|f| f.path.clone()).collect();
    let extra = m
        .roles
        .iter()
        .filter(|(r, _)| *r != "dict_dir")
        .map(|(_, p)| p.clone())
        .chain(m.voices.iter().filter_map(|v| v.reference.clone()));
    for e in extra.collect::<Vec<_>>() {
        if !paths.contains(&e) {
            paths.push(e);
        }
    }
    m.files = paths
        .into_iter()
        .map(|path| {
            let full = dir.join(safe_relative(&path)?);
            let bytes = std::fs::metadata(&full).map_err(|e| format!("{}: {e}", full.display()))?.len();
            Ok(FileEntry {
                sha256: sha256_file(&full)?,
                path,
                bytes,
            })
        })
        .collect::<Result<_, String>>()?;
    m.check()?;
    write(dir, &m)?;
    Ok(m)
}

pub fn write(dir: &Path, m: &Manifest) -> Result<(), String> {
    let p = dir.join(FILE);
    let text = serde_json::to_string_pretty(m).map_err(|e| e.to_string())?;
    std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))
}

/// Verifies `from` (sizes and hashes), copies it into `root/<name>`, moves large ONNX weights
/// into external files so they are mapped rather than copied into private memory, and writes the
/// updated manifest. The old copy, if any, is replaced only after the new one verifies.
pub fn install(from: &Path, root: &Path) -> Result<PathBuf, String> {
    let m = Manifest::read(from)?;
    m.verify(from, true)?;
    std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let dest = root.join(&m.name);
    let tmp = root.join(format!(".{}.part", m.name));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    }
    let result = (|| {
        for f in &m.files {
            let rel = safe_relative(&f.path)?;
            let to = tmp.join(&rel);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            std::fs::copy(from.join(&rel), &to).map_err(|e| format!("{}: {e}", to.display()))?;
        }
        if let Some(d) = m.roles.get("dict_dir") {
            copy_dir(&from.join(safe_relative(d)?), &tmp.join(d))?;
        }
        let mut out = m.clone();
        externalize_all(&tmp, &mut out)?;
        out.check()?;
        write(&tmp, &out)?;
        out.verify(&tmp, true)?;
        Ok::<_, String>(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if dest.exists() {
        let old = root.join(format!(".{}.old", m.name));
        let _ = std::fs::remove_dir_all(&old);
        std::fs::rename(&dest, &old).map_err(|e| format!("{}: {e}", dest.display()))?;
        let _ = std::fs::remove_dir_all(&old);
    }
    std::fs::rename(&tmp, &dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    Ok(dest)
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for e in std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))? {
        let e = e.map_err(|e| e.to_string())?;
        let ty = e.file_type().map_err(|e| e.to_string())?;
        if ty.is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()))?;
        } else if ty.is_file() {
            std::fs::copy(e.path(), to.join(e.file_name())).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Rewrites every ONNX role file above 1 MB that still holds its weights inline.
fn externalize_all(dir: &Path, m: &mut Manifest) -> Result<(), String> {
    let onnx: Vec<String> = m.roles.values().filter(|p| p.ends_with(".onnx")).cloned().collect();
    for p in onnx {
        let path = dir.join(&p);
        let stem = Path::new(&p)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let weights = Path::new(&p)
            .with_file_name(format!("{stem}.weights"))
            .to_string_lossy()
            .replace('\\', "/");
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if m.files.iter().any(|f| f.path == weights) || size < 1 << 20 {
            continue;
        }
        let moved = super::onnx_ext::externalize_file(&path)?;
        if moved == 0 {
            let _ = std::fs::remove_file(dir.join(&weights));
            continue;
        }
        for name in [&p, &weights] {
            let full = dir.join(name);
            let entry = FileEntry {
                path: name.clone(),
                bytes: std::fs::metadata(&full).map_err(|e| e.to_string())?.len(),
                sha256: sha256_file(&full)?,
            };
            match m.files.iter_mut().find(|f| f.path == *name) {
                Some(f) => *f = entry,
                None => m.files.push(entry),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(dir: &Path) -> Manifest {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("model.onnx"), b"not really a model").unwrap();
        std::fs::write(dir.join("tokens.txt"), b"a 1\nb 2\n").unwrap();
        let json = r#"{"name":"test-voice","engine":"vits","sample_rate":22050,"licence":"MIT",
            "roles":{"model":"model.onnx","tokens":"tokens.txt"},"files":[],
            "voices":[{"id":"amy","sid":0},{"id":"bob","sid":1,"name":"Bobby"}]}"#;
        std::fs::write(dir.join(FILE), json).unwrap();
        stamp(dir).unwrap()
    }
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("skyclimb-speak-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }
    #[test]
    fn stamp_verify_and_lookup() {
        let d = tmp("manifest");
        let m = sample(&d);
        assert_eq!(m.files.len(), 2);
        assert_eq!(m.files.iter().find(|f| f.path == "tokens.txt").unwrap().bytes, 8);
        m.verify(&d, true).unwrap();
        assert_eq!(m.voice(None).unwrap().id, "amy");
        assert_eq!(m.voice(Some("1")).unwrap().id, "bob");
        assert_eq!(m.voice(Some("bobby")).unwrap().id, "bob");
        assert!(m.voice(Some("carol")).is_err());
        // Same size, different content: only the hash check notices.
        std::fs::write(d.join("tokens.txt"), b"a 1\nc 2\n").unwrap();
        m.verify(&d, false).unwrap();
        assert!(m.verify(&d, true).unwrap_err().contains("sha256"));
        std::fs::write(d.join("tokens.txt"), b"short").unwrap();
        assert!(m.verify(&d, false).unwrap_err().contains("bytes"));
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn rejects_bad_manifests() {
        let base = r#""engine":"vits","sample_rate":22050,"licence":"MIT","voices":[{"id":"a"}]"#;
        let h = "0".repeat(64);
        let ok = format!(
            r#"{{"name":"v",{base},"roles":{{"model":"m.onnx","tokens":"t.txt"}},"files":[{{"path":"m.onnx","bytes":1,"sha256":"{h}"}},{{"path":"t.txt","bytes":1,"sha256":"{h}"}}]}}"#
        );
        Manifest::parse(&ok).unwrap();
        for bad in [
            ok.replace("\"m.onnx\",\"bytes\"", "\"../m.onnx\",\"bytes\""),
            ok.replace("\"m.onnx\",\"bytes\"", "\"C:/m.onnx\",\"bytes\""),
            ok.replace(&h, "xyz"),
            ok.replace(",\"tokens\":\"t.txt\"", ""),
            ok.replace("\"name\":\"v\"", "\"name\":\"../v\""),
            ok.replace("\"vits\"", "\"gguf\""),
        ] {
            assert!(Manifest::parse(&bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn install_copies_and_refuses_tampered() {
        let src = tmp("install-src");
        let root = tmp("install-root");
        sample(&src);
        let dest = install(&src, &root).unwrap();
        assert_eq!(dest, root.join("test-voice"));
        assert!(dest.join("model.onnx").is_file());
        Manifest::read(&dest).unwrap().verify(&dest, true).unwrap();
        assert_eq!(installed(&root).len(), 1);
        // Tamper with the source after stamping: install must refuse and keep the old copy.
        std::fs::write(src.join("model.onnx"), b"not really a modeL").unwrap();
        assert!(install(&src, &root).unwrap_err().contains("sha256"));
        assert!(dest.join("model.onnx").is_file());
        assert!(!root.join(".test-voice.part").exists());
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&root);
    }
}
