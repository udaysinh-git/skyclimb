//! Per-user locations. Everything lives under `%LOCALAPPDATA%\skyclimb\voice`.

use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("skyclimb").join("voice")
}

pub fn models_dir() -> PathBuf {
    data_dir().join("models")
}

pub fn timing_log() -> PathBuf {
    data_dir().join("timing.jsonl")
}

/// Empty working directory for the Claude Code child, so no project CLAUDE.md or settings apply.
pub fn claude_cwd() -> PathBuf {
    data_dir().join("claude-cwd")
}
