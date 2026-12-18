//! Where skyclimb keeps its files: `%LOCALAPPDATA%\skyclimb`, or `SKYCLIMB_HOME` when set (checks point
//! it at a test-only folder and remove that afterwards).

use std::path::PathBuf;

pub fn home() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("SKYCLIMB_HOME").filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(h));
    }
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("skyclimb"))
}

/// Milliseconds since the Unix epoch (the wall clock the voice pop-up uses for word times).
pub fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Writes `data` to `path` through a temporary file and a rename, so a reader never sees half a file.
pub fn write_atomic(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}
