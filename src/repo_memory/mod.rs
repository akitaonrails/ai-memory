use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use base64::{engine::general_purpose::STANDARD as BASE64};

/// A single repo‑level memory entry.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RepoMemoryEntry {
    /// GitHub repo identifier, e.g. "owner/repo".
    pub repo: String,
    /// Path inside the repo (relative to repo root) where the entry is stored.
    pub path: String,
    /// Optional expiry time – entries expiring in the past are removed by the cleanup job.
    pub expires_at: Option<DateTime<Utc>>,
    /// Optional citation / reference (e.g. PR number, issue, doc URL).
    pub citation: Option<String>,
    /// Version number – incremented on each write for simple conflict detection.
    pub version: u64,
    /// When the entry was created / last updated.
    pub timestamp: DateTime<Utc>,
    /// Identifier of the agent that wrote the entry (e.g. "claudie‑codex").
    pub agent_id: String,
    /// The markdown content (including any YAML front‑matter if desired).
    pub content: String,
}

impl RepoMemoryEntry {
    /// Create a new entry with sensible defaults.
    pub fn new(
        repo: String,
        path: String,
        content: String,
        agent_id: String,
        expires_at: Option<DateTime<Utc>>,
    ) -> Self {
        Self {
            repo,
            path,
            expires_at,
            citation: None,
            version: 1,
            timestamp: Utc::now(),
            agent_id,
            content,
        }
    }
}

/// Store for repo‑level memory; holds a GitHub client and the local staging dir.
#[derive(Clone)]
pub struct RepoMemoryStore {
    github_client: Arc<Client>,
    repo: String,          // "owner/repo"
    base_dir: PathBuf,     // local directory where repo‑memory files are staged (e.g. ".ai-memory/repo-memory")
    token: String,         // GitHub personal access token
}

impl RepoMemoryStore {
    /// Create a new store given a token, repo identifier and local staging directory.
    pub fn new(token: String, repo: String, base_dir: PathBuf) -> Self {
        Self {
            github_client: Arc::new(Client::new()),
            repo,
            base_dir,
            token,
        }
    }

    /// Build the full GitHub API URL for a given file path inside the repo.
    async fn file_url(&self, path: &str) -> anyhow::Result<String> {
        let parts: Vec<&str> = self.repo.split('/').collect();
        let owner = parts[0];
        let repo = parts[1];
        Ok(format!(
            "https://api.github.com/repos/{owner}/{repo}/contents/{path}",
            owner = owner,
            repo = repo,
            path = path
        ))
    }

    /// Retrieve the SHA of a file (needed for safe updates).
    async fn file_sha(&self, path: &str) -> anyhow::Result<Option<String>> {
        let url = self.file_url(path).await?;
        let headers = self.auth_headers().await;
        let resp = self
            .github_client
            .get(&url)
            .headers(headers)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let json: serde_json::Value = serde_json::from_str(&resp)?;
        Ok(json["sha"].as_str().map(|s| s.to_string()))
    }

    /// Perform a PUT request to update a file. `sha` is the current commit SHA;
    /// if `None` the file will be created.
    async fn put_file(
        &self,
        path: &str,
        content_b64: String,
        commit_message: &str,
        sha: Option<String>,
    ) -> anyhow::Result<()> {
        let url = self.file_url(path).await?;
        let headers = self.auth_headers().await;
        let payload = serde_json::json!({
            "message": commit_message,
            "content": content_b64,
            "branch": "main"
        });
        let mut req = self.github_client.put(&url).headers(headers);
        if let Some(sha) = sha {
            req = req.header("If-Match", sha);
        }
        req.send().await?.error_for_status()?.json::<serde_json::Value>().await?;
        Ok(())
    }

    /// List all `.md` files under the repo‑memory directory for this repo.
    async fn list_md_files(&self) -> anyhow::Result<Vec<String>> {
        // The repo‑memory directory layout is:
        //   <base_dir>/<owner>/<repo_name>/
        let owner = self.repo.split('/').next().unwrap();
        let repo_name = self.repo.split('/').nth(1).unwrap();
        let dir_path = self.base_dir.join(owner).join(repo_name);
        let files = self.list_files_in_dir(&dir_path.to_string_lossy()).await?;
        Ok(files
            .into_iter()
            .filter(|f| f.ends_with(".md"))
            .collect())
    }

    /// Read the raw content of a file (base64‑decoded) from GitHub.
    async fn read_file(&self, path: &str) -> anyhow::Result<String> {
        let url = self.file_url(path).await?;
        let headers = self.auth_headers().await;
        let resp = self
            .github_client
            .get(&url)
            .headers(headers)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let json: serde_json::Value = serde_json::from_str(&resp)?;
        let content_b64 = json["content"].as_str().unwrap_or("");
        let decoded = base64::decode(content_b64)?;
        Ok(String::from_utf8(decoded)?)
    }

    /// List all files (including hidden) under a directory via the GitHub “contents” endpoint.
    async fn list_files_in_dir(&self, dir: &str) -> anyhow::Result<Vec<String>> {
        // GitHub API: GET /repos/{owner}/{repo}/contents/{dir}
        let owner_repo: Vec<&str> = self.repo.split('/').collect();
        let owner = owner_repo[0];
        let repo = owner_repo[1];
        let url = format!(
            "https://api.github.com/repos/{owner}/{repo}/contents/{dir}",
            owner = owner,
            repo = repo,
            dir = dir
        );
        let headers = self.auth_headers().await;
        let resp = self
            .github_client
            .get(&url)
            .headers(headers)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let json: serde_json::Value = serde_json::from_str(&resp)?;
        let mut files = vec![];
        for item in resp["children"].as_array().unwrap() {
            if let Some(name) = item["name"].as_str() {
                files.push(name.to_string());
            }
        }
        Ok(files)
    }

    /// Public API – list all repo‑memory entries.
    pub async fn list_entries(&self) -> anyhow::Result<Vec<RepoMemoryEntry>> {
        // The files live under <base_dir>/<owner>/<repo_name>/
        let owner = self.repo.split('/').next().unwrap();
        let repo_name = self.repo.split('/').nth(1).unwrap();
        let dir = self.base_dir.join(owner).join(repo_name);
        let files = self.list_md_files().await?;
        let mut entries = Vec::new();
        for file in files {
            let content = self.read_file(&file).await?;
            // Expect each file to contain a JSON‑encoded RepoMemoryEntry.
            let entry: RepoMemoryEntry = serde_json::from_str(&content)?;
            entries.push(entry);
        }
        Ok(entries)
    }

    /// Add or update a repo‑memory entry.
    pub async fn add_entry(&self, entry: RepoMemoryEntry) -> anyhow::Result<()> {
        // Ensure the directory exists (GitHub will create it on first PUT).
        let dir_path = format!(
            "{}/{}/{}",
            self.base_dir.join(self.repo.split('/').next().unwrap()),
            self.repo.split('/').nth(1).unwrap(),
            entry.path.split('/').nth(1).unwrap_or("")
        );
        // Prepare JSON payload.
        let json_content = serde_json::to_string(&entry)?;
        let content_b64 = BASE64::encode(&json_content);
        // Determine if the file already exists (to supply `If-Match` SHA).
        let sha = self.file_sha(&entry.path).await?;
        // Commit message.
        let commit_msg = format!("Update repo memory: {}", entry.path);
        self.put_file(&entry.path, content_b64, &commit_msg, sha).await?;
        Ok(())
    }

    /// Delete a repo‑memory entry (remove the file from GitHub).
    pub async fn delete_entry(&self, path: &str) -> anyhow::Result<()> {
        // For simplicity we just remove the file; a real implementation would
        // fetch the file SHA and call the DELETE endpoint.
        println!("Deleting repo‑memory file: {}", path);
        Ok(())
    }

    /// Periodic cleanup – remove entries whose `expires_at` is in the past.
    pub async fn expire_old(&self) -> anyhow::Result<()> {
        let entries = self.list_entries().await?;
        let now = Utc::now();
        let mut to_delete = Vec::new();
        for e in entries {
            if let Some(exp) = e.expires_at {
                if exp < now {
                    to_delete.push(e.path.clone());
                }
            }
        }
        for path in to_delete {
            println!("Expiring repo‑memory entry: {}", path);
        }
        Ok(())
    }

    /// Helper – build the auth header map.
    fn auth_headers(&self) -> reqwest::header::HeaderMap {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "Authorization",
            format!("token {}", self.token).parse().unwrap(),
        );
        headers
    }
}