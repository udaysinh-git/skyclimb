//! The keyword-spotting model: one pinned archive from the official sherpa-onnx `kws-models`
//! release, checked by SHA-256, from which only the int8 model files, `tokens.txt` and
//! `bpe.model` are kept (each checked again by SHA-256). The archive is treated as untrusted
//! data: entries are matched by exact name and nothing else is written.

use std::fs;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub struct ModelFile {
    /// Name inside the archive (below the top folder).
    pub archive_name: &'static str,
    /// Name in the installed model folder.
    pub name: &'static str,
    pub sha256: &'static str,
    pub bytes: u64,
}

pub struct ModelSpec {
    pub id: &'static str,
    pub licence: &'static str,
    pub url: &'static str,
    pub archive_sha256: &'static str,
    pub archive_bytes: u64,
    pub top: &'static str,
    pub files: &'static [ModelFile],
}

/// English streaming Zipformer keyword spotter trained on GigaSpeech, 3.3 M parameters, BPE 500.
/// From https://github.com/k2-fsa/sherpa-onnx/releases/tag/kws-models (hash from the release's
/// checksum.txt, checked again after download in December 2026).
pub const GIGASPEECH_3M: ModelSpec = ModelSpec {
    id: "kws-gigaspeech-3.3m-2024-01-01",
    licence: "Apache-2.0 (k2-fsa sherpa-onnx kws-models release)",
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01.tar.bz2",
    archive_sha256: "f170013b4716e41b62b9bfd809687c207cef798ef9bc6534d524e17af9b6561a",
    archive_bytes: 17_626_723,
    top: "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01",
    files: &[
        ModelFile {
            archive_name: "encoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx",
            name: "encoder.int8.onnx",
            sha256: "1e721676515bcd42a186979733981213c66c80db680e1cc582dfedf3be76e678",
            bytes: 4_807_159,
        },
        ModelFile {
            archive_name: "decoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx",
            name: "decoder.int8.onnx",
            sha256: "e40ff43297abe815e8898494c17e71bba2152d9d40fa3eb803f75d0f7533329a",
            bytes: 277_985,
        },
        ModelFile {
            archive_name: "joiner-epoch-12-avg-2-chunk-16-left-64.int8.onnx",
            name: "joiner.int8.onnx",
            sha256: "eae9da0c7e1e6c6a3f4cc42d167899c388f6c6701b94cb96320e4f55df79624c",
            bytes: 163_380,
        },
        ModelFile {
            archive_name: "tokens.txt",
            name: "tokens.txt",
            sha256: "fd2ded4050a55d2b1578870ba8697d02371980217806b7558bd0a5cc60f3ba53",
            bytes: 5_006,
        },
        ModelFile {
            archive_name: "bpe.model",
            name: "bpe.model",
            sha256: "c8a2a0129c4ab8e463164c142f82d25649661b122c8cd0b7aab5c9e80b90ad24",
            bytes: 244_837,
        },
    ],
};

/// `%LOCALAPPDATA%\skyclimb\voice\models`, shared with skyclimb-voice.
pub fn models_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("skyclimb")
        .join("voice")
        .join("models")
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

impl ModelSpec {
    /// The default install folder.
    pub fn dir(&self) -> PathBuf {
        models_dir().join(self.id)
    }

    /// True when every file in `dir` has its pinned size. (Hashes are checked when installing.)
    pub fn is_installed(&self, dir: &Path) -> bool {
        self.files
            .iter()
            .all(|f| fs::metadata(dir.join(f.name)).map(|m| m.len() == f.bytes).unwrap_or(false))
    }

    /// Downloads the archive (asking first unless `assume_yes`) and installs into `dir`.
    pub fn download(&self, dir: &Path, assume_yes: bool) -> Result<(), String> {
        if self.is_installed(dir) {
            eprintln!("already installed in {}", dir.display());
            return Ok(());
        }
        eprintln!("Wake-phrase model {} is not installed.", self.id);
        eprintln!(
            "  download: {:.1} MB from github.com (official sherpa-onnx release), SHA-256 checked",
            self.archive_bytes as f64 / 1e6
        );
        eprintln!("  keeps:    {:.1} MB in {}", self.kept_bytes() as f64 / 1e6, dir.display());
        eprintln!("  licence:  {}", self.licence);
        if !assume_yes {
            eprint!("Download now? [y/N] ");
            let _ = std::io::stderr().flush();
            let mut answer = String::new();
            std::io::stdin().lock().read_line(&mut answer).map_err(|e| e.to_string())?;
            if !matches!(answer.trim(), "y" | "Y" | "yes") {
                return Err("download declined".into());
            }
        }
        let resp = ureq::get(self.url).call().map_err(|e| format!("download failed: {e}"))?;
        let mut data = Vec::with_capacity(self.archive_bytes as usize);
        resp.into_reader()
            .take(self.archive_bytes + 1)
            .read_to_end(&mut data)
            .map_err(|e| format!("download failed: {e}"))?;
        self.install_archive_bytes(&data, dir)
    }

    pub fn kept_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.bytes).sum()
    }

    /// Installs from an archive already on disk. No network.
    pub fn install_from(&self, archive: &Path, dir: &Path) -> Result<(), String> {
        let data = fs::read(archive).map_err(|e| format!("{}: {e}", archive.display()))?;
        self.install_archive_bytes(&data, dir)
    }

    fn install_archive_bytes(&self, data: &[u8], dir: &Path) -> Result<(), String> {
        let digest = sha256_hex(data);
        if data.len() as u64 != self.archive_bytes || digest != self.archive_sha256 {
            return Err(format!(
                "archive size {} / sha256 {} does not match the pinned {} / {}",
                data.len(),
                digest,
                self.archive_bytes,
                self.archive_sha256
            ));
        }
        let mut found: Vec<Option<Vec<u8>>> = vec![None; self.files.len()];
        let mut ar = tar::Archive::new(bzip2::read::BzDecoder::new(data));
        for entry in ar.entries().map_err(|e| format!("archive: {e}"))? {
            let mut entry = entry.map_err(|e| format!("archive: {e}"))?;
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let path = entry
                .path()
                .map_err(|e| format!("archive: {e}"))?
                .to_string_lossy()
                .replace('\\', "/");
            let Some(i) = self.files.iter().position(|f| path == format!("{}/{}", self.top, f.archive_name)) else {
                continue;
            };
            let f = &self.files[i];
            if entry.size() != f.bytes {
                return Err(format!("{}: size {} is not the pinned {}", f.archive_name, entry.size(), f.bytes));
            }
            let mut buf = Vec::with_capacity(f.bytes as usize);
            entry.read_to_end(&mut buf).map_err(|e| format!("archive: {e}"))?;
            found[i] = Some(buf);
        }
        fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        for (f, buf) in self.files.iter().zip(found) {
            let buf = buf.ok_or_else(|| format!("{} is missing from the archive", f.archive_name))?;
            let digest = sha256_hex(&buf);
            if digest != f.sha256 {
                return Err(format!("{}: sha256 {} is not the pinned {}", f.archive_name, digest, f.sha256));
            }
            let dest = dir.join(f.name);
            let part = dest.with_extension("part");
            fs::write(&part, &buf).map_err(|e| format!("cannot write {}: {e}", part.display()))?;
            fs::rename(&part, &dest).map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
            eprintln!("  {} ({} bytes, SHA-256 checked)", f.name, f.bytes);
        }
        Ok(())
    }
}

/// The installed model: `SKYCLIMB_WAKE_MODEL` if set, else the default folder if complete.
pub fn find_installed() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("SKYCLIMB_WAKE_MODEL") {
        let d = PathBuf::from(d);
        return GIGASPEECH_3M.is_installed(&d).then_some(d);
    }
    let d = GIGASPEECH_3M.dir();
    GIGASPEECH_3M.is_installed(&d).then_some(d)
}

/// Model files found in a folder: `encoder*.onnx`, `decoder*.onnx`, `joiner*.onnx` (int8
/// preferred), `tokens.txt` and `bpe.model`.
pub struct ModelFiles {
    pub encoder: PathBuf,
    pub decoder: PathBuf,
    pub joiner: PathBuf,
    pub tokens: PathBuf,
}

impl ModelFiles {
    pub fn find(dir: &Path) -> Result<Self, String> {
        let entries: Vec<PathBuf> = fs::read_dir(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        let pick = |stem: &str| -> Result<PathBuf, String> {
            let mut v: Vec<&PathBuf> = entries
                .iter()
                .filter(|p| {
                    let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    n.starts_with(stem) && n.ends_with(".onnx")
                })
                .collect();
            v.sort_by_key(|p| (!p.to_string_lossy().contains("int8"), p.to_path_buf()));
            v.first()
                .map(|p| p.to_path_buf())
                .ok_or_else(|| format!("no {stem}*.onnx in {}", dir.display()))
        };
        let tokens = dir.join("tokens.txt");
        if !tokens.is_file() {
            return Err(format!("no tokens.txt in {}", dir.display()));
        }
        Ok(Self {
            encoder: pick("encoder")?,
            decoder: pick("decoder")?,
            joiner: pick("joiner")?,
            tokens,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_wrong_archive() {
        let dir = std::env::temp_dir().join("skyclimb-wake-test-never-written");
        let err = GIGASPEECH_3M.install_archive_bytes(b"not an archive", &dir).unwrap_err();
        assert!(err.contains("does not match"), "{err}");
        assert!(!dir.exists());
    }
}
