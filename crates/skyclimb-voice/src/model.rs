//! The speech model: pinned URLs and SHA-256 hashes, downloaded once into the per-user data
//! directory after the user agrees to the size. Nothing is bundled in the repository.

use std::fs::{self, File};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub struct ModelFile {
    pub name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub bytes: u64,
}

pub struct ModelSpec {
    pub id: &'static str,
    pub licence: &'static str,
    pub files: &'static [ModelFile],
}

/// Kroko community English streaming Zipformer2 transducer (int8), as packaged for sherpa-onnx.
/// Pinned to Hugging Face commit 572aaf4e2e0c603c3fc2a574d096e755a178faa1.
pub const KROKO_EN: ModelSpec = ModelSpec {
    id: "kroko-en-2025-08-06",
    licence: "CC-BY-SA (Banafo Kroko community model, https://huggingface.co/Banafo/Kroko-ASR)",
    files: &[
        ModelFile {
            name: "encoder.onnx",
            url: "https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-kroko-2025-08-06/resolve/572aaf4e2e0c603c3fc2a574d096e755a178faa1/encoder.onnx",
            sha256: "d4881c57449d581e0770fd53fa66c2fdc6cd167d92ece7c715e603defc96d9d4",
            bytes: 70_092_599,
        },
        ModelFile {
            name: "decoder.onnx",
            url: "https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-kroko-2025-08-06/resolve/572aaf4e2e0c603c3fc2a574d096e755a178faa1/decoder.onnx",
            sha256: "455ba38466fce8d5a57e7db68a323b684079ca4d9e1dd93a740d9b2429aae3b1",
            bytes: 617_488,
        },
        ModelFile {
            name: "joiner.onnx",
            url: "https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-kroko-2025-08-06/resolve/572aaf4e2e0c603c3fc2a574d096e755a178faa1/joiner.onnx",
            sha256: "d406f616736350e2a7df3e39398b78eb2fc1a2ca6973a19d3853fa3227e25b52",
            bytes: 336_817,
        },
        ModelFile {
            name: "tokens.txt",
            url: "https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-kroko-2025-08-06/resolve/572aaf4e2e0c603c3fc2a574d096e755a178faa1/tokens.txt",
            sha256: "396dbeb5f4858875690716084f54e90d339679d0ba3e6b5b584f3d7589254d2d",
            bytes: 6_310,
        },
    ],
};

impl ModelSpec {
    pub fn dir(&self) -> PathBuf {
        crate::paths::models_dir().join(self.id)
    }

    fn missing(&self) -> Vec<&ModelFile> {
        let dir = self.dir();
        self.files
            .iter()
            .filter(|f| fs::metadata(dir.join(f.name)).map(|m| m.len() != f.bytes).unwrap_or(true))
            .collect()
    }

    /// Returns the model directory, downloading missing files first. Asks on stdin unless
    /// `assume_yes`.
    pub fn ensure(&self, assume_yes: bool) -> Result<PathBuf, String> {
        let dir = self.dir();
        let missing = self.missing();
        if missing.is_empty() {
            return Ok(dir);
        }
        let need: u64 = missing.iter().map(|f| f.bytes).sum();
        eprintln!("Speech model {} is not installed.", self.id);
        eprintln!("  download: {:.1} MB from huggingface.co, SHA-256 checked", need as f64 / 1e6);
        eprintln!("  into:     {}", dir.display());
        eprintln!("  licence:  {}", self.licence);
        if !assume_yes {
            eprint!("Download now? [y/N] ");
            let _ = std::io::stderr().flush();
            let mut answer = String::new();
            std::io::stdin().lock().read_line(&mut answer).map_err(|e| e.to_string())?;
            if !matches!(answer.trim(), "y" | "Y" | "yes") {
                return Err("model download declined; run again with --yes or `skyclimb-voice download-model`".into());
            }
        }
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        for f in missing {
            download(f, &dir.join(f.name))?;
        }
        Ok(dir)
    }
}

fn download(f: &ModelFile, dest: &Path) -> Result<(), String> {
    let part = dest.with_extension("part");
    eprintln!("  fetching {} ({:.1} MB)", f.name, f.bytes as f64 / 1e6);
    let resp = ureq::get(f.url).call().map_err(|e| format!("download of {} failed: {e}", f.name))?;
    let mut reader = resp.into_reader();
    let mut out = File::create(&part).map_err(|e| format!("cannot write {}: {e}", part.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut got: u64 = 0;
    let mut next_report = 10u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("download of {} failed: {e}", f.name))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        got += n as u64;
        if f.bytes > 5_000_000 && got * 100 / f.bytes >= next_report {
            eprintln!("    {}%", next_report);
            next_report += 10;
        }
        if got > f.bytes {
            break;
        }
    }
    drop(out);
    let digest: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != f.bytes || digest != f.sha256 {
        let _ = fs::remove_file(&part);
        return Err(format!(
            "{}: size {} / sha256 {} does not match the pinned {} / {}",
            f.name, got, digest, f.bytes, f.sha256
        ));
    }
    fs::rename(&part, dest).map_err(|e| e.to_string())?;
    Ok(())
}
