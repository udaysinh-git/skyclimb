//! The detector model files: where they live, the pinned downloads, verification.
//!
//! Files go under `%LOCALAPPDATA%\skyclimb\perceive\models` and are fetched only by the explicit
//! CLI command `skyclimb-perceive models fetch`. Nothing downloads at run time.

use std::path::{Path, PathBuf};

use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider, BCryptHash, BCryptOpenAlgorithmProvider,
};
use windows::core::PCWSTR;

pub struct Pinned {
    pub file: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
    pub note: &'static str,
}

/// OmniParser v2 `icon_detect` exported to ONNX (fp32, 640 input), pinned to a commit of the
/// onnx-community export. The upstream weights are Microsoft's `microsoft/OmniParser-v2.0`
/// `icon_detect/model.pt` (sha256 dab3d4351ad00b035db829909a4db98354d5a90f6990e4ac00222a9a95d4bf57,
/// AGPL-3.0).
pub const FP32: Pinned = Pinned {
    file: "icon_detect_fp32.onnx",
    url: "https://huggingface.co/onnx-community/OmniParser-v2.0_icon_detect/resolve/f0fbccdf5f56c2a689f669b95cb4f67bcf4e12b1/onnx/model.onnx",
    sha256: "c0d3d261e3368a5e51fe0d632c5d62e4bd4da489ac4b95fbbee450eb640e36fe",
    size: 80_305_670,
    note: "fp32 ONNX export of OmniParser v2 icon_detect (AGPL-3.0 weights)",
};

/// The int8 (Conv layers, QDQ) quantisation made by the research script
/// (`E:\tmp\skyclimb-perceive\code\quant_det.py`) from the same weights. It cannot be downloaded;
/// `models import <file>` copies it in after checking this hash.
pub const INT8: Pinned = Pinned {
    file: "icon_detect_640_int8.onnx",
    url: "",
    sha256: "39bb2c53207e4539556840f83851703d0b33ce3b01c2810922849d917adf7e58",
    size: 20_940_469,
    note: "int8 QDQ quantisation of the same detector (AGPL-3.0 weights)",
};

pub fn dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("skyclimb").join("perceive").join("models")
}

/// The best model present: int8 first (smaller, faster), then fp32.
pub fn best() -> Option<PathBuf> {
    [INT8.file, FP32.file].iter().map(|f| dir().join(f)).find(|p| p.is_file())
}

pub fn sha256(data: &[u8]) -> Result<String, String> {
    // SAFETY: BCrypt one-shot hash with a provider opened and closed here.
    unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        let st = BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, PCWSTR::null(), Default::default());
        if st.is_err() {
            return Err(format!("BCryptOpenAlgorithmProvider: {st:?}"));
        }
        let mut out = [0u8; 32];
        let st = BCryptHash(alg, None, data, &mut out);
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        if st.is_err() {
            return Err(format!("BCryptHash: {st:?}"));
        }
        Ok(out.iter().map(|b| format!("{b:02x}")).collect())
    }
}

pub fn verify(path: &Path, p: &Pinned) -> Result<(), String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let h = sha256(&data)?;
    if h != p.sha256 {
        return Err(format!("{}: sha256 {h}, expected {}", path.display(), p.sha256));
    }
    Ok(())
}

/// Downloads the pinned fp32 model with the system's curl.exe, checks its hash, then moves it in.
pub fn fetch() -> Result<PathBuf, String> {
    let d = dir();
    std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    let dst = d.join(FP32.file);
    if dst.is_file() && verify(&dst, &FP32).is_ok() {
        return Ok(dst);
    }
    let part = d.join(format!("{}.part", FP32.file));
    let st = std::process::Command::new("curl.exe")
        .args(["-L", "--fail", "--silent", "--show-error", "--max-time", "900", "-o"])
        .arg(&part)
        .arg(FP32.url)
        .status()
        .map_err(|e| format!("curl.exe: {e}"))?;
    if !st.success() {
        let _ = std::fs::remove_file(&part);
        return Err(format!("download failed: {st}"));
    }
    if let Err(e) = verify(&part, &FP32) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, &dst).map_err(|e| e.to_string())?;
    Ok(dst)
}

/// Copies an int8 model in after checking it against the pinned hash.
pub fn import(src: &Path) -> Result<PathBuf, String> {
    verify(src, &INT8)?;
    let d = dir();
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    let dst = d.join(INT8.file);
    std::fs::copy(src, &dst).map_err(|e| e.to_string())?;
    Ok(dst)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sha256_known_value() {
        assert_eq!(
            super::sha256(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
