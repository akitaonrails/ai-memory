use serde::Deserialize;
use std::path::PathBuf;

/// Configuration for repo‑level memory.
#[derive(Debug, Deserialize, Clone)]
pub struct RepoMemoryConfig {
    /// Directory (relative to the project root) where repo‑memory files are stored.
    /// Default: ".ai-memory/repo-memory"
    pub dir: PathBuf,
    /// GitHub token with `repo` scope (read/write). The token is stored in the
    /// existing secret‑management system; this struct just references it.
    pub token: String,
}