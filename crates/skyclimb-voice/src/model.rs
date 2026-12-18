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

/// NVIDIA Parakeet TDT 110M English transducer (int8), as packaged by k2-fsa for sherpa-onnx
/// (release `asr-models`, archive `sherpa-onnx-nemo-parakeet_tdt_transducer_110m-en-36000-int8`).
/// The csukuangfj Hugging Face repository of that name is empty, so the files come from a
/// per-file mirror pinned to commit 66a4fa70643dc7ce25c9b38b2f87e1b35ddad33d. The hashes below
/// are of the files in the official release archive; the mirror's LFS hashes match them.
/// Run as a non-streaming model: the open clause is re-decoded for partials.
pub const PARAKEET_110M: ModelSpec = ModelSpec {
    id: "parakeet-tdt-110m-en-int8",
    licence: "CC-BY-4.0 (NVIDIA parakeet-tdt_ctc-110m, https://huggingface.co/nvidia/parakeet-tdt_ctc-110m)",
    files: &[
        ModelFile {
            name: "encoder.int8.onnx",
            url: "https://huggingface.co/punitd/sherpa-onnx-nemo-parakeet_tdt_transducer_110m-en-36000-int8/resolve/66a4fa70643dc7ce25c9b38b2f87e1b35ddad33d/encoder.int8.onnx",
            sha256: "0f35509ddeb9b39002fb077d979a9fe74f06eb0bc4dd5c34f512f82e5111d657",
            bytes: 131_113_202,
        },
        ModelFile {
            name: "decoder.int8.onnx",
            url: "https://huggingface.co/punitd/sherpa-onnx-nemo-parakeet_tdt_transducer_110m-en-36000-int8/resolve/66a4fa70643dc7ce25c9b38b2f87e1b35ddad33d/decoder.int8.onnx",
            sha256: "f7c331c5504c2e593c76ed22b728e3f554af6c4a383dde862e719ced08b1da19",
            bytes: 3_955_863,
        },
        ModelFile {
            name: "joiner.int8.onnx",
            url: "https://huggingface.co/punitd/sherpa-onnx-nemo-parakeet_tdt_transducer_110m-en-36000-int8/resolve/66a4fa70643dc7ce25c9b38b2f87e1b35ddad33d/joiner.int8.onnx",
            sha256: "bf7dff69e9f2cdbe9943d70da358f38b361c115ba0105bae7e908e0d6ec782f6",
            bytes: 1_411_403,
        },
        ModelFile {
            name: "tokens.txt",
            url: "https://huggingface.co/punitd/sherpa-onnx-nemo-parakeet_tdt_transducer_110m-en-36000-int8/resolve/66a4fa70643dc7ce25c9b38b2f87e1b35ddad33d/tokens.txt",
            sha256: "450e56bd2f036fe5b6aa821865838cc5aa9d8b0106134ce9a9ba0664abe6cd10",
            bytes: 9_953,
        },
    ],
};

/// The recognisers offered with `--model`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeechModel {
    /// Default: most accurate on Indian-accented English at the same memory.
    Parakeet,
    /// Streaming Zipformer: partials straight from the stream, less accurate.
    Kroko,
}

impl SpeechModel {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "parakeet" | "parakeet-110m" => Some(Self::Parakeet),
            "kroko" => Some(Self::Kroko),
            _ => None,
        }
    }

    pub fn spec(self) -> &'static ModelSpec {
        match self {
            Self::Parakeet => &PARAKEET_110M,
            Self::Kroko => &KROKO_EN,
        }
    }

    /// Non-streaming models re-decode the open clause instead of streaming it.
    pub fn offline(self) -> bool {
        matches!(self, Self::Parakeet)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Parakeet => "parakeet",
            Self::Kroko => "kroko",
        }
    }
}

impl ModelSpec {
    pub fn dir(&self) -> PathBuf {
        crate::paths::models_dir().join(self.id)
    }

    fn missing(&self) -> Vec<&ModelFile> {
        let dir = self.dir();
        self.files
            .iter()
            // A file whose weights were moved out (see `externalize_dir`) counts as installed.
            .filter(|f| {
                let p = dir.join(f.name);
                let converted = p.is_file() && p.with_extension("weights").is_file();
                !converted && fs::metadata(&p).map(|m| m.len() != f.bytes).unwrap_or(true)
            })
            .collect()
    }

    /// Returns the model directory, downloading missing files first. Asks on stdin unless
    /// `assume_yes`.
    pub fn ensure(&self, assume_yes: bool) -> Result<PathBuf, String> {
        let dir = self.dir();
        let missing = self.missing();
        if missing.is_empty() {
            // Installs from before the weights were moved out are converted once, in place.
            externalize_dir(&dir)?;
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
        externalize_dir(&dir)?;
        Ok(dir)
    }
}

impl ModelSpec {
    /// Installs the model from files already on disk (same names as the pinned files), each
    /// checked against its pinned size and SHA-256 before it is copied. No network.
    pub fn install_from(&self, src: &Path) -> Result<PathBuf, String> {
        let dir = self.dir();
        let missing = self.missing();
        if missing.is_empty() {
            externalize_dir(&dir)?;
            return Ok(dir);
        }
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        for f in missing {
            let from = src.join(f.name);
            let data = fs::read(&from).map_err(|e| format!("{}: {e}", from.display()))?;
            let digest: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
            if data.len() as u64 != f.bytes || digest != f.sha256 {
                return Err(format!(
                    "{}: size {} / sha256 {} does not match the pinned {} / {}",
                    from.display(),
                    data.len(),
                    digest,
                    f.bytes,
                    f.sha256
                ));
            }
            let part = dir.join(f.name).with_extension("part");
            fs::write(&part, &data).map_err(|e| format!("cannot write {}: {e}", part.display()))?;
            fs::rename(&part, dir.join(f.name)).map_err(|e| e.to_string())?;
            eprintln!("  copied {} (SHA-256 checked)", f.name);
        }
        externalize_dir(&dir)?;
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

/// Moves the weights of every large `.onnx` file in `dir` into a `.weights` file next to it (see
/// `onnx_ext`). Files already done are skipped. Returns (file, bytes moved) per converted file.
pub fn externalize_dir(dir: &Path) -> Result<Vec<(String, usize)>, String> {
    let mut done = Vec::new();
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "onnx"))
        .collect();
    files.sort();
    for f in files {
        let big = fs::metadata(&f).map(|m| m.len() > 4_000_000).unwrap_or(false);
        if big && !f.with_extension("weights").is_file() {
            let n = crate::onnx_ext::externalize_file(&f)?;
            done.push((f.file_name().unwrap_or_default().to_string_lossy().into_owned(), n));
        }
    }
    Ok(done)
}
