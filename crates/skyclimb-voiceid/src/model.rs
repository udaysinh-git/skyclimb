//! Speaker-embedding models: single `.onnx` files from the official sherpa-onnx
//! `speaker-recongition-models` release (the tag is spelled that way), pinned by size and
//! SHA-256. Downloaded once into `%LOCALAPPDATA%\skyclimb\voice\models\<id>\` after the user
//! agrees, then rewritten so the weights are mapped from a file instead of copied into private
//! memory (see `onnx_ext`).

use std::fs::{self, File};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const RELEASE: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/";

#[derive(Debug)]
pub struct ModelSpec {
    /// Folder name and the id written into profiles.
    pub id: &'static str,
    /// File name in the release.
    pub file: &'static str,
    pub sha256: &'static str,
    pub bytes: u64,
    pub licence: &'static str,
    /// Bumped when the stored embeddings would no longer be comparable (another file, other
    /// preprocessing). A profile made with another version is refused.
    pub version: u32,
}

/// Name of the installed model inside its folder.
pub const MODEL_FILE: &str = "model.onnx";

/// The recommended model (see INTEGRATION.md for the measurements behind the choice).
pub const DEFAULT: &ModelSpec = &CAMPLUS_ZH_EN_ADVANCED;

/// 3D-Speaker CAM++ trained on Chinese and English speech ("advanced"), 192-dim embeddings,
/// about 7 M parameters. Of the release's models it held up best in noise and babble at the
/// CPU cost of the smallest ones.
pub const CAMPLUS_ZH_EN_ADVANCED: ModelSpec = ModelSpec {
    id: "3dspeaker-campplus-zh-en-advanced",
    file: "3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx",
    sha256: "53cab20ba8f2eb2f6e2d89ecc18e88ef3222169b61b4419cbc13666744a4574b",
    bytes: 28_281_165,
    licence: "Apache-2.0 (3D-Speaker, modelscope iic/speech_campplus_sv_zh_en_16k-common_advanced)",
    version: 1,
};

/// Every model the CLI can fetch for comparison. Only [`DEFAULT`] is recommended.
pub const CANDIDATES: &[&ModelSpec] = &[
    &CAMPLUS_ZH_EN_ADVANCED,
    &ModelSpec {
        id: "3dspeaker-campplus-en-voxceleb",
        file: "3dspeaker_speech_campplus_sv_en_voxceleb_16k.onnx",
        sha256: "98daf9bcf1c8abf3db374fec4c27a5eda7c58705bb3f180d057b085a72a88bb5",
        bytes: 29_596_979,
        licence: "Apache-2.0 (3D-Speaker)",
        version: 1,
    },
    &ModelSpec {
        id: "3dspeaker-eres2net-en-voxceleb",
        file: "3dspeaker_speech_eres2net_sv_en_voxceleb_16k.onnx",
        sha256: "c4947caf150b8502fdd75bbe4089b971ab1ec42e90ee3ba547faca2cde44d9ee",
        bytes: 26_485_264,
        licence: "Apache-2.0 (3D-Speaker)",
        version: 1,
    },
    &ModelSpec {
        id: "wespeaker-campplus-en-voxceleb",
        file: "wespeaker_en_voxceleb_CAM++.onnx",
        sha256: "00eddc01af58afef93d870df1138e41711619b4b7c1c505b48106ee003daa833",
        bytes: 29_281_675,
        licence: "Apache-2.0 (WeSpeaker)",
        version: 1,
    },
    &ModelSpec {
        id: "wespeaker-campplus-lm-en-voxceleb",
        file: "wespeaker_en_voxceleb_CAM++_LM.onnx",
        sha256: "0be5daa2973ccf935ff75016ac908e78a2b8bba6b0d92a4d51474a6f4e767704",
        bytes: 29_281_678,
        licence: "Apache-2.0 (WeSpeaker)",
        version: 1,
    },
    &ModelSpec {
        id: "wespeaker-resnet34-en-voxceleb",
        file: "wespeaker_en_voxceleb_resnet34.onnx",
        sha256: "6928c40c3b5c695352998c261cb6f2250c4e52a991e324c0f63c2e10fe7c31f8",
        bytes: 26_534_404,
        licence: "Apache-2.0 (WeSpeaker)",
        version: 1,
    },
    &ModelSpec {
        id: "wespeaker-resnet34-lm-en-voxceleb",
        file: "wespeaker_en_voxceleb_resnet34_LM.onnx",
        sha256: "ce2c5db3fb2c438f1d58de35577c951bc27ea0d41ef74968de4a480a1a59e39b",
        bytes: 26_530_589,
        licence: "Apache-2.0 (WeSpeaker)",
        version: 1,
    },
    &ModelSpec {
        id: "nemo-titanet-small-en",
        file: "nemo_en_titanet_small.onnx",
        sha256: NEMO_TITANET_SMALL_SHA256,
        bytes: 40_257_283,
        licence: "CC-BY-4.0 (NVIDIA NeMo titanet_small)",
        version: 1,
    },
    &ModelSpec {
        id: "nemo-speakernet-en",
        file: "nemo_en_speakerverification_speakernet.onnx",
        sha256: NEMO_SPEAKERNET_SHA256,
        bytes: 23_411_863,
        licence: "CC-BY-4.0 (NVIDIA NeMo speakerverification_speakernet)",
        version: 1,
    },
];

// GitHub lists no asset digest for the two NeMo files; these are from the release's
// checksum.txt and match the files downloaded in December 2026.
const NEMO_TITANET_SMALL_SHA256: &str = "ad4a1802485d8b34c722d2a9d04249662f2ece5d28a7a039063ca22f515a789e";
const NEMO_SPEAKERNET_SHA256: &str = "d204dc8aac0014b8543f05fc8e310510c7022bc65b6452c203ec205ef7a66b23";

/// `%LOCALAPPDATA%\skyclimb\voice`, shared with skyclimb-voice.
pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("skyclimb")
        .join("voice")
}

/// `%LOCALAPPDATA%\skyclimb\voice\models`, shared with skyclimb-voice.
pub fn models_dir() -> PathBuf {
    data_dir().join("models")
}

pub fn find(id: &str) -> Option<&'static ModelSpec> {
    CANDIDATES.iter().copied().find(|m| m.id == id)
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

impl ModelSpec {
    pub fn url(&self) -> String {
        format!("{RELEASE}{}", self.file)
    }

    /// The default install folder.
    pub fn dir(&self) -> PathBuf {
        models_dir().join(self.id)
    }

    /// True when `dir` holds this model, either as downloaded (pinned size) or with its weights
    /// already moved out. Hashes are checked when installing.
    pub fn is_installed(&self, dir: &Path) -> bool {
        let p = dir.join(MODEL_FILE);
        let converted = p.is_file() && p.with_extension("weights").is_file();
        converted || fs::metadata(&p).map(|m| m.len() == self.bytes).unwrap_or(false)
    }

    /// Downloads the model (asking on stdin first unless `assume_yes`) into `dir`.
    pub fn download(&self, dir: &Path, assume_yes: bool) -> Result<(), String> {
        if self.is_installed(dir) {
            eprintln!("already installed in {}", dir.display());
            return prepare(dir);
        }
        eprintln!("Voice ID model {} is not installed.", self.id);
        eprintln!(
            "  download: {:.1} MB from github.com (official sherpa-onnx release), SHA-256 checked",
            self.bytes as f64 / 1e6
        );
        eprintln!("  into:     {}", dir.display());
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
        fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let part = dir.join(MODEL_FILE).with_extension("part");
        let resp = ureq::get(&self.url()).call().map_err(|e| format!("download failed: {e}"))?;
        let mut reader = resp.into_reader().take(self.bytes + 1);
        let mut out = File::create(&part).map_err(|e| format!("cannot write {}: {e}", part.display()))?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        let mut got = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|e| format!("download failed: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            got += n as u64;
        }
        drop(out);
        let digest: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if got != self.bytes || digest != self.sha256 {
            let _ = fs::remove_file(&part);
            return Err(format!(
                "size {got} / sha256 {digest} does not match the pinned {} / {}",
                self.bytes, self.sha256
            ));
        }
        fs::rename(&part, dir.join(MODEL_FILE)).map_err(|e| e.to_string())?;
        eprintln!("  {} ({} bytes, SHA-256 checked)", self.file, self.bytes);
        prepare(dir)
    }

    /// Installs from a copy of the release file already on disk. No network.
    pub fn install_from(&self, file: &Path, dir: &Path) -> Result<(), String> {
        let data = fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
        let digest = sha256_hex(&data);
        if data.len() as u64 != self.bytes || digest != self.sha256 {
            return Err(format!(
                "{}: size {} / sha256 {} does not match the pinned {} / {}",
                file.display(),
                data.len(),
                digest,
                self.bytes,
                self.sha256
            ));
        }
        fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let part = dir.join(MODEL_FILE).with_extension("part");
        fs::write(&part, &data).map_err(|e| format!("cannot write {}: {e}", part.display()))?;
        fs::rename(&part, dir.join(MODEL_FILE)).map_err(|e| e.to_string())?;
        prepare(dir)
    }
}

/// Moves the weights out of `model.onnx` (once) and writes the lean ONNX Runtime config next
/// to it. Safe to call on a folder that is already prepared.
pub fn prepare(dir: &Path) -> Result<(), String> {
    let model = dir.join(MODEL_FILE);
    if !model.with_extension("weights").is_file() {
        crate::onnx_ext::externalize_file(&model)?;
    }
    Ok(())
}

/// The installed default model folder, or `SKYCLIMB_VOICEID_MODEL` if set.
pub fn find_installed() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("SKYCLIMB_VOICEID_MODEL") {
        let d = PathBuf::from(d);
        return d.join(MODEL_FILE).is_file().then_some(d);
    }
    let d = DEFAULT.dir();
    DEFAULT.is_installed(&d).then_some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_wrong_file() {
        let tmp = std::env::temp_dir().join(format!("skyclimb-voiceid-model-test-{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();
        let f = tmp.join("x.onnx");
        fs::write(&f, b"not a model").unwrap();
        let dir = tmp.join("never-written");
        let err = DEFAULT.install_from(&f, &dir).unwrap_err();
        assert!(err.contains("does not match"), "{err}");
        assert!(!dir.exists());
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn ids_are_unique_and_pinned() {
        for (i, a) in CANDIDATES.iter().enumerate() {
            assert_eq!(a.sha256.len(), 64, "{}", a.id);
            for b in &CANDIDATES[i + 1..] {
                assert_ne!(a.id, b.id);
            }
        }
        assert!(find(DEFAULT.id).is_some());
    }
}
