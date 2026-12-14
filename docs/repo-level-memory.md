# Repo‑Level Memory

`ai-memory` now supports a **repo‑level memory store** that lives inside the target GitHub repository.  This gives agents a persistent, versioned, and auditable place to store decisions, notes, and context that can be shared across sessions and across different agents.

## How it works

* **Storage location** – a directory called `.ai-memory/repo-memory/<owner>/<repo>/` inside the repository.  
* **File format** – each entry is a Markdown file (`.md`) that contains a JSON‑encoded `RepoMemoryEntry` struct (see the source for the exact schema).  
* **Versioning** – every write creates a new commit on the repository’s default branch (`main`).  The commit message is generated automatically (`Update repo memory: <path>`).  
* **Expiration** – each entry may specify an `expires_at` timestamp.  A background job runs hourly and either deletes the file or marks it as expired (currently it just logs the intention).

## API (MCP)

| Tool | Description |
|------|-------------|
| `list-repo-memory <owner/repo> [path]` | Returns a JSON array of all memory entries (optionally filtered by `path`). |
| `get-repo-memory <owner/repo> <file_path>` | Returns the full entry for the given file path. |
| `set-repo-memory <owner/repo> <file_path> <json_payload>` | Creates or updates the entry. The payload must be a JSON object that conforms to `RepoMemoryEntry`. |
| `delete-repo-memory <owner/repo> <file_path>` | Removes the file from the repository (and thus from the memory store). |

## Configuration

The feature is enabled via the existing `ai-memory` configuration file (`AI_MEMORY_CONF` environment variable or `config.toml`).  Example entry:

```toml
[repo_memory]
dir = ".ai-memory/repo-memory"   # where the files are staged locally
token = "ghp_XXXXXXXXXXXXXXXXXXXX" # GitHub token with repo scope
```

## Usage example (pseudo‑code)

```rust
let repo = "myorg/my-project".to_string();
let store = RepoMemoryStore::new(
    "ghp_...".into(),
    repo,
    std::path::PathBuf::from(".ai-memory/repo-memory"),
).await?;

// Create a new entry
let entry = RepoMemoryEntry::new(
    repo.clone(),
    "docs/README.md".into(),
    "## Decision log\n- 2026‑08‑24: switched to Git‑backed memory".into(),
    "claudie-codex".into(),
    None, // no expiry
);
store.add_entry(entry).await?;

// List all entries for the repo
let entries = store.list_entries().await?;
println!("{} entries found", entries.len());
```

## Benefits

* **Cross‑agent context** – any agent (Claude, Codex, custom agents) can read the same repo‑scoped memory.  
* **Auditability** – Git history gives a clear record of who wrote what and when.  
* **Expiration** – stale entries can be automatically removed, preventing memory bloat.  
* **Zero extra runtime cost** – the heavy lifting is done by the existing GitHub API; no extra database is required.

## Migration

If you already have an `ai-memory` installation, just add the `[repo_memory]` section to your config and restart the service.  Existing agents will continue to work unchanged; the new tools become available instantly.

--- 

*For more details, see the source code in `src/repo_memory/`.*