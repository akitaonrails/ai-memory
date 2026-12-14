//! GitHub Contents API storage for allowlisted, repository-scoped memory.

use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use jiff::Timestamp;
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

const MEMORY_DIRECTORY: &str = ".ai-memory/repo-memory";
const GITHUB_API_BASE: &str = "https://api.github.com";
const MAX_CONTENT_BYTES: usize = 1024 * 1024;
const MAX_CITATION_CHARS: usize = 1000;
const MAX_AGENT_ID_CHARS: usize = 200;

/// Errors returned by the repository-memory storage service.
#[derive(Debug, Error)]
pub enum RepoMemoryError {
    /// The caller supplied invalid repository-memory parameters.
    #[error("{0}")]
    InvalidInput(String),
    /// The repository is not in the server's configured allowlist.
    #[error("repository is not enabled for repo memory: {0}")]
    RepositoryNotAllowed(String),
    /// A concurrent write changed the file after it was read.
    #[error("repo-memory change conflicted with a concurrent write; read the entry and retry")]
    Conflict,
    /// GitHub returned a non-success status.
    #[error("GitHub API request failed with status {0}")]
    GitHubStatus(StatusCode),
    /// A repository file could not be decoded or validated.
    #[error("invalid repo-memory file: {0}")]
    InvalidStoredEntry(String),
    /// No GitHub token and repository allowlist were configured.
    #[error("repo-memory service is not configured")]
    NotConfigured,
    /// The request could not be sent or decoded.
    #[error("repo-memory request failed: {0}")]
    Request(String),
}

/// One repository memory entry, returned as Markdown content and metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepoMemoryEntry {
    /// GitHub repository identifier in `owner/repository` form.
    pub repo: String,
    /// Source path inside the repository associated with this entry.
    pub path: String,
    /// Creation or last-update timestamp in RFC 3339 format.
    pub timestamp: String,
    /// Optional RFC 3339 time after which the entry is hidden and marked expired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Optional provenance reference, such as a pull request URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation: Option<String>,
    /// Agent identifier supplied by the writer.
    pub agent_id: String,
    /// Monotonically increasing version for this repository/path pair.
    pub version: u64,
    /// Expiry status, retained in Git history for audit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Markdown body of the memory entry.
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RepoMemoryFrontmatter {
    repo: String,
    path: String,
    timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    citation: Option<String>,
    agent_id: String,
    version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubContentItem {
    #[serde(rename = "type")]
    kind: String,
    path: String,
}

#[derive(Debug, Deserialize)]
struct GitHubFile {
    content: String,
    encoding: String,
    sha: String,
}

/// GitHub Contents API client restricted to a configured repository allowlist.
#[derive(Clone)]
pub struct RepoMemoryService {
    client: reqwest::Client,
    token: SecretString,
    allowed_repositories: Arc<BTreeSet<String>>,
    api_base: String,
}

impl RepoMemoryService {
    /// Construct a service with a GitHub token and repository allowlist.
    ///
    /// # Errors
    /// Returns an error if the token or allowlist is invalid or the HTTP client
    /// cannot be initialized.
    pub fn new(
        token: SecretString,
        allowed_repositories: Vec<String>,
    ) -> Result<Self, RepoMemoryError> {
        Self::with_api_base(token, allowed_repositories, GITHUB_API_BASE)
    }

    fn with_api_base(
        token: SecretString,
        allowed_repositories: Vec<String>,
        api_base: &str,
    ) -> Result<Self, RepoMemoryError> {
        if token.expose_secret().trim().is_empty() {
            return Err(RepoMemoryError::InvalidInput(
                "AI_MEMORY_GITHUB_TOKEN must not be blank".into(),
            ));
        }

        let mut allowed = BTreeSet::new();
        for repository in allowed_repositories {
            let repository = repository.trim().to_owned();
            validate_repository(&repository)?;
            allowed.insert(repository);
        }
        if allowed.is_empty() {
            return Err(RepoMemoryError::InvalidInput(
                "repo_memory.allowed_repositories must contain at least one owner/repo".into(),
            ));
        }

        let client = reqwest::Client::builder()
            .user_agent(concat!("ai-memory/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| RepoMemoryError::Request(error.to_string()))?;

        Ok(Self {
            client,
            token,
            allowed_repositories: Arc::new(allowed),
            api_base: api_base.trim_end_matches('/').to_owned(),
        })
    }

    /// Return the repositories this service is permitted to access.
    pub fn allowed_repositories(&self) -> impl Iterator<Item = &str> {
        self.allowed_repositories.iter().map(String::as_str)
    }

    /// List active, unexpired entries in an allowlisted repository.
    pub async fn list_entries(
        &self,
        repository: &str,
    ) -> Result<Vec<RepoMemoryEntry>, RepoMemoryError> {
        self.ensure_allowed(repository)?;
        let paths = self.list_file_paths(repository).await?;
        let mut entries = Vec::new();
        for stored_path in paths {
            let Some((entry, _sha)) = self.read_storage_file(repository, &stored_path).await?
            else {
                continue;
            };
            if entry.repo != repository || stored_path != storage_path(&entry.path) {
                return Err(RepoMemoryError::InvalidStoredEntry(format!(
                    "repository or path metadata does not match {repository}"
                )));
            }
            if !entry_is_expired(&entry)? && entry.status.as_deref() != Some("expired") {
                entries.push(entry);
            }
        }
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(entries)
    }

    /// Get one active, unexpired entry by its source path.
    pub async fn get_entry(
        &self,
        repository: &str,
        path: &str,
    ) -> Result<Option<RepoMemoryEntry>, RepoMemoryError> {
        self.ensure_allowed(repository)?;
        validate_memory_path(path)?;
        let Some((entry, _sha)) = self.read_file(repository, path).await? else {
            return Ok(None);
        };
        if entry.repo != repository || entry.path != path {
            return Err(RepoMemoryError::InvalidStoredEntry(
                "entry metadata does not match its repository path".into(),
            ));
        }
        if entry.status.as_deref() == Some("expired") || entry_is_expired(&entry)? {
            return Ok(None);
        }
        Ok(Some(entry))
    }

    /// Create or update an entry, failing if GitHub reports a write conflict.
    pub async fn set_entry(
        &self,
        repository: &str,
        path: &str,
        content: String,
        agent_id: String,
        citation: Option<String>,
        expires_at: Option<String>,
    ) -> Result<RepoMemoryEntry, RepoMemoryError> {
        self.ensure_allowed(repository)?;
        validate_memory_path(path)?;
        validate_new_entry(
            &content,
            &agent_id,
            citation.as_deref(),
            expires_at.as_deref(),
        )?;

        let existing = self.read_file(repository, path).await?;
        if let Some((existing_entry, _)) = &existing
            && (existing_entry.repo != repository || existing_entry.path != path)
        {
            return Err(RepoMemoryError::InvalidStoredEntry(
                "entry metadata does not match its repository path".into(),
            ));
        }
        let version = existing
            .as_ref()
            .map(|(entry, _)| {
                entry.version.checked_add(1).ok_or_else(|| {
                    RepoMemoryError::InvalidStoredEntry("entry version is exhausted".into())
                })
            })
            .transpose()?
            .unwrap_or(1);
        let entry = RepoMemoryEntry {
            repo: repository.to_owned(),
            path: path.to_owned(),
            timestamp: Timestamp::now().to_string(),
            expires_at,
            citation,
            agent_id,
            version,
            status: None,
            content,
        };
        let sha = existing.map(|(_, sha)| sha);
        self.write_entry(repository, &entry, sha.as_deref()).await?;
        Ok(entry)
    }

    /// Delete one entry from the current branch while retaining its Git history.
    pub async fn delete_entry(
        &self,
        repository: &str,
        path: &str,
    ) -> Result<bool, RepoMemoryError> {
        self.ensure_allowed(repository)?;
        validate_memory_path(path)?;
        let Some((entry, sha)) = self.read_file(repository, path).await? else {
            return Ok(false);
        };
        if entry.repo != repository || entry.path != path {
            return Err(RepoMemoryError::InvalidStoredEntry(
                "entry metadata does not match its repository path".into(),
            ));
        }
        let url = self.file_url(repository, path)?;
        let response = self
            .authorized(self.client.delete(url))
            .json(&serde_json::json!({
                "message": format!("Delete repo memory: {path}"),
                "sha": sha,
            }))
            .send()
            .await
            .map_err(|error| RepoMemoryError::Request(error.to_string()))?;
        self.check_write_response(response).await?;
        Ok(true)
    }

    /// Mark expired entries across all allowlisted repositories.
    pub async fn expire_all(&self) -> Result<usize, RepoMemoryError> {
        let mut expired_count = 0;
        for repository in self.allowed_repositories() {
            expired_count += self.expire_repository(repository).await?;
        }
        Ok(expired_count)
    }

    async fn expire_repository(&self, repository: &str) -> Result<usize, RepoMemoryError> {
        let paths = self.list_file_paths(repository).await?;
        let mut expired_count = 0;
        for storage_path in paths {
            let Some((mut entry, sha)) = self.read_storage_file(repository, &storage_path).await?
            else {
                continue;
            };
            if storage_path != storage_path_for_entry(&entry) {
                return Err(RepoMemoryError::InvalidStoredEntry(
                    "path metadata does not match its stored filename".into(),
                ));
            }
            if entry.status.as_deref() == Some("expired") || !entry_is_expired(&entry)? {
                continue;
            }
            entry.status = Some("expired".into());
            entry.timestamp = Timestamp::now().to_string();
            entry.version = entry.version.checked_add(1).ok_or_else(|| {
                RepoMemoryError::InvalidStoredEntry("entry version is exhausted".into())
            })?;
            self.write_entry(repository, &entry, Some(&sha)).await?;
            expired_count += 1;
        }
        Ok(expired_count)
    }

    async fn list_file_paths(&self, repository: &str) -> Result<Vec<String>, RepoMemoryError> {
        let url = self.directory_url(repository)?;
        let response = self
            .authorized(self.client.get(url).query(&[("per_page", "1000")]))
            .send()
            .await
            .map_err(|error| RepoMemoryError::Request(error.to_string()))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        let response = self.check_read_response(response).await?;
        let items: Vec<GitHubContentItem> = response
            .json()
            .await
            .map_err(|error| RepoMemoryError::Request(error.to_string()))?;
        Ok(items
            .into_iter()
            .filter(|item| item.kind == "file" && item.path.ends_with(".md"))
            .map(|item| item.path)
            .collect())
    }

    async fn read_file(
        &self,
        repository: &str,
        memory_path: &str,
    ) -> Result<Option<(RepoMemoryEntry, String)>, RepoMemoryError> {
        let storage_path = storage_path(memory_path);
        self.read_storage_file(repository, &storage_path).await
    }

    async fn read_storage_file(
        &self,
        repository: &str,
        storage_path: &str,
    ) -> Result<Option<(RepoMemoryEntry, String)>, RepoMemoryError> {
        self.ensure_allowed(repository)?;
        validate_storage_path(storage_path)?;
        let url = self.content_url(repository, storage_path)?;
        let response = self
            .authorized(self.client.get(url))
            .send()
            .await
            .map_err(|error| RepoMemoryError::Request(error.to_string()))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response = self.check_read_response(response).await?;
        let file: GitHubFile = response
            .json()
            .await
            .map_err(|error| RepoMemoryError::Request(error.to_string()))?;
        if file.encoding != "base64" {
            return Err(RepoMemoryError::InvalidStoredEntry(
                "GitHub returned a non-base64 file".into(),
            ));
        }
        let compact_base64: String = file
            .content
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        let content = BASE64
            .decode(compact_base64)
            .map_err(|error| RepoMemoryError::InvalidStoredEntry(error.to_string()))?;
        if content.len() > MAX_CONTENT_BYTES + 8192 {
            return Err(RepoMemoryError::InvalidStoredEntry(
                "repository-memory file exceeds the supported size".into(),
            ));
        }
        let markdown = String::from_utf8(content)
            .map_err(|error| RepoMemoryError::InvalidStoredEntry(error.to_string()))?;
        Ok(Some((parse_entry(&markdown)?, file.sha)))
    }

    async fn write_entry(
        &self,
        repository: &str,
        entry: &RepoMemoryEntry,
        sha: Option<&str>,
    ) -> Result<(), RepoMemoryError> {
        let url = self.file_url(repository, &entry.path)?;
        let markdown = format_entry(entry)?;
        let mut payload = serde_json::json!({
            "message": format!("Update repo memory: {}", entry.path),
            "content": BASE64.encode(markdown.as_bytes()),
        });
        if let Some(sha) = sha {
            payload["sha"] = serde_json::Value::String(sha.to_owned());
        }
        let response = self
            .authorized(self.client.put(url))
            .json(&payload)
            .send()
            .await
            .map_err(|error| RepoMemoryError::Request(error.to_string()))?;
        self.check_write_response(response).await
    }

    fn ensure_allowed(&self, repository: &str) -> Result<(), RepoMemoryError> {
        validate_repository(repository)?;
        if !self.allowed_repositories.contains(repository) {
            return Err(RepoMemoryError::RepositoryNotAllowed(repository.to_owned()));
        }
        Ok(())
    }

    fn directory_url(&self, repository: &str) -> Result<String, RepoMemoryError> {
        self.ensure_allowed(repository)?;
        Ok(format!(
            "{}/repos/{repository}/contents/{MEMORY_DIRECTORY}",
            self.api_base
        ))
    }

    fn file_url(&self, repository: &str, memory_path: &str) -> Result<String, RepoMemoryError> {
        self.ensure_allowed(repository)?;
        validate_memory_path(memory_path)?;
        self.content_url(repository, &storage_path(memory_path))
    }

    fn content_url(&self, repository: &str, storage_path: &str) -> Result<String, RepoMemoryError> {
        self.ensure_allowed(repository)?;
        validate_storage_path(storage_path)?;
        Ok(format!(
            "{}/repos/{repository}/contents/{}",
            self.api_base, storage_path
        ))
    }

    fn authorized(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request
            .bearer_auth(self.token.expose_secret())
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
    }

    async fn check_read_response(
        &self,
        response: reqwest::Response,
    ) -> Result<reqwest::Response, RepoMemoryError> {
        let status = response.status();
        if status.is_success() {
            Ok(response)
        } else {
            Err(RepoMemoryError::GitHubStatus(status))
        }
    }

    async fn check_write_response(
        &self,
        response: reqwest::Response,
    ) -> Result<(), RepoMemoryError> {
        match response.status() {
            status if status.is_success() => Ok(()),
            StatusCode::CONFLICT => Err(RepoMemoryError::Conflict),
            status => Err(RepoMemoryError::GitHubStatus(status)),
        }
    }
}

/// Convert an internal service failure to the MCP error class callers can act on.
pub fn map_error(error: RepoMemoryError) -> rmcp::ErrorData {
    match error {
        RepoMemoryError::InvalidInput(message) | RepoMemoryError::RepositoryNotAllowed(message) => {
            rmcp::ErrorData::invalid_params(message, None)
        }
        RepoMemoryError::Conflict => rmcp::ErrorData::internal_error(
            "repo-memory change conflicted with a concurrent write; read the entry and retry",
            None,
        ),
        RepoMemoryError::GitHubStatus(_)
        | RepoMemoryError::InvalidStoredEntry(_)
        | RepoMemoryError::NotConfigured
        | RepoMemoryError::Request(_) => rmcp::ErrorData::internal_error(error.to_string(), None),
    }
}

fn validate_repository(repository: &str) -> Result<(), RepoMemoryError> {
    let mut parts = repository.split('/');
    let owner = parts.next().unwrap_or_default();
    let name = parts.next().unwrap_or_default();
    let valid_component = |component: &str| {
        !component.is_empty()
            && component.len() <= 100
            && component
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            && component != "."
            && component != ".."
    };
    if parts.next().is_some() || !valid_component(owner) || !valid_component(name) {
        return Err(RepoMemoryError::InvalidInput(
            "repo must be a GitHub owner/repository identifier".into(),
        ));
    }
    Ok(())
}

fn validate_memory_path(path: &str) -> Result<(), RepoMemoryError> {
    if path.is_empty()
        || path.len() > 1024
        || path.starts_with('/')
        || path.contains('\\')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || path.chars().any(char::is_control)
    {
        return Err(RepoMemoryError::InvalidInput(
            "path must be a normalized relative repository path".into(),
        ));
    }
    Ok(())
}

fn validate_storage_path(path: &str) -> Result<(), RepoMemoryError> {
    let prefix = format!("{MEMORY_DIRECTORY}/");
    let filename = path.strip_prefix(&prefix).unwrap_or_default();
    let Some(hash) = filename.strip_suffix(".md") else {
        return Err(RepoMemoryError::InvalidInput(
            "invalid internal repo-memory storage path".into(),
        ));
    };
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(RepoMemoryError::InvalidInput(
            "invalid internal repo-memory storage path".into(),
        ));
    }
    Ok(())
}

fn validate_new_entry(
    content: &str,
    agent_id: &str,
    citation: Option<&str>,
    expires_at: Option<&str>,
) -> Result<(), RepoMemoryError> {
    if content.trim().is_empty() || content.len() > MAX_CONTENT_BYTES {
        return Err(RepoMemoryError::InvalidInput(format!(
            "content must be non-empty and no larger than {MAX_CONTENT_BYTES} bytes"
        )));
    }
    if agent_id.trim().is_empty() || agent_id.chars().count() > MAX_AGENT_ID_CHARS {
        return Err(RepoMemoryError::InvalidInput(format!(
            "agent_id must contain 1-{MAX_AGENT_ID_CHARS} characters"
        )));
    }
    if citation.is_some_and(|value| value.chars().count() > MAX_CITATION_CHARS) {
        return Err(RepoMemoryError::InvalidInput(format!(
            "citation must be at most {MAX_CITATION_CHARS} characters"
        )));
    }
    if let Some(expires_at) = expires_at {
        Timestamp::from_str(expires_at).map_err(|error| {
            RepoMemoryError::InvalidInput(format!("expires_at must be RFC 3339: {error}"))
        })?;
    }
    Ok(())
}

fn entry_is_expired(entry: &RepoMemoryEntry) -> Result<bool, RepoMemoryError> {
    let Some(expires_at) = entry.expires_at.as_deref() else {
        return Ok(false);
    };
    let expires_at = Timestamp::from_str(expires_at).map_err(|error| {
        RepoMemoryError::InvalidStoredEntry(format!("invalid expires_at timestamp: {error}"))
    })?;
    Ok(expires_at <= Timestamp::now())
}

fn storage_path(memory_path: &str) -> String {
    let digest = Sha256::digest(memory_path.as_bytes());
    let filename = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("{MEMORY_DIRECTORY}/{filename}.md")
}

fn storage_path_for_entry(entry: &RepoMemoryEntry) -> String {
    storage_path(&entry.path)
}

fn format_entry(entry: &RepoMemoryEntry) -> Result<String, RepoMemoryError> {
    let frontmatter = RepoMemoryFrontmatter {
        repo: entry.repo.clone(),
        path: entry.path.clone(),
        timestamp: entry.timestamp.clone(),
        expires_at: entry.expires_at.clone(),
        citation: entry.citation.clone(),
        agent_id: entry.agent_id.clone(),
        version: entry.version,
        status: entry.status.clone(),
    };
    let yaml = serde_saphyr::to_string(&frontmatter)
        .map_err(|error| RepoMemoryError::InvalidStoredEntry(error.to_string()))?;
    Ok(format!("---\n{yaml}---\n\n{}", entry.content))
}

fn parse_entry(markdown: &str) -> Result<RepoMemoryEntry, RepoMemoryError> {
    let rest = markdown
        .strip_prefix("---\n")
        .ok_or_else(|| RepoMemoryError::InvalidStoredEntry("missing YAML front matter".into()))?;
    let (yaml, body) = rest.split_once("\n---\n").ok_or_else(|| {
        RepoMemoryError::InvalidStoredEntry("unterminated YAML front matter".into())
    })?;
    let metadata: RepoMemoryFrontmatter = serde_saphyr::from_str(yaml)
        .map_err(|error| RepoMemoryError::InvalidStoredEntry(error.to_string()))?;
    validate_repository(&metadata.repo)?;
    validate_memory_path(&metadata.path)?;
    Timestamp::from_str(&metadata.timestamp).map_err(|error| {
        RepoMemoryError::InvalidStoredEntry(format!("invalid timestamp: {error}"))
    })?;
    if metadata
        .status
        .as_deref()
        .is_some_and(|status| status != "expired")
    {
        return Err(RepoMemoryError::InvalidStoredEntry(
            "unknown entry status".into(),
        ));
    }
    Ok(RepoMemoryEntry {
        repo: metadata.repo,
        path: metadata.path,
        timestamp: metadata.timestamp,
        expires_at: metadata.expires_at,
        citation: metadata.citation,
        agent_id: metadata.agent_id,
        version: metadata.version,
        status: metadata.status,
        content: body.strip_prefix('\n').unwrap_or(body).to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use axum::extract::{OriginalUri, State};
    use axum::http::{HeaderMap, Method, StatusCode as HttpStatus};
    use axum::response::{IntoResponse, Response};
    use axum::routing::any;
    use axum::{Json, Router};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex as AsyncMutex;

    #[derive(Clone, Default)]
    struct MockGithub {
        files: Arc<AsyncMutex<HashMap<String, MockFile>>>,
        force_conflict: Arc<AtomicBool>,
        force_validation_error: Arc<AtomicBool>,
        next_sha: Arc<AtomicUsize>,
        saw_bearer_token: Arc<AtomicBool>,
    }

    #[derive(Clone)]
    struct MockFile {
        content: String,
        sha: String,
    }

    async fn mock_github(
        State(state): State<MockGithub>,
        method: Method,
        uri: OriginalUri,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        if headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            == Some("Bearer test-token")
        {
            state.saw_bearer_token.store(true, Ordering::SeqCst);
        }

        let Some(path) = uri.path().strip_prefix("/repos/example/project/contents/") else {
            return HttpStatus::NOT_FOUND.into_response();
        };
        if path == MEMORY_DIRECTORY && method == Method::GET {
            let files = state.files.lock().await;
            let items: Vec<_> = files
                .keys()
                .map(|path| serde_json::json!({"type": "file", "path": path}))
                .collect();
            return Json(items).into_response();
        }

        if !path.starts_with(&format!("{MEMORY_DIRECTORY}/")) {
            return HttpStatus::NOT_FOUND.into_response();
        }

        match method {
            Method::GET => {
                let files = state.files.lock().await;
                let Some(file) = files.get(path) else {
                    return HttpStatus::NOT_FOUND.into_response();
                };
                Json(serde_json::json!({
                    "content": format!("{}\n", BASE64.encode(file.content.as_bytes())),
                    "encoding": "base64",
                    "sha": file.sha,
                }))
                .into_response()
            }
            Method::PUT => {
                if state.force_conflict.swap(false, Ordering::SeqCst) {
                    return HttpStatus::CONFLICT.into_response();
                }
                if state.force_validation_error.swap(false, Ordering::SeqCst) {
                    return HttpStatus::UNPROCESSABLE_ENTITY.into_response();
                }
                let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&body) else {
                    return HttpStatus::BAD_REQUEST.into_response();
                };
                let Some(encoded) = payload.get("content").and_then(serde_json::Value::as_str)
                else {
                    return HttpStatus::BAD_REQUEST.into_response();
                };
                let Ok(content) = BASE64.decode(encoded) else {
                    return HttpStatus::BAD_REQUEST.into_response();
                };
                let expected_sha = payload.get("sha").and_then(serde_json::Value::as_str);
                let mut files = state.files.lock().await;
                match (files.get(path), expected_sha) {
                    (Some(_), None) => return HttpStatus::CONFLICT.into_response(),
                    (Some(existing), Some(expected)) if existing.sha != expected => {
                        return HttpStatus::CONFLICT.into_response();
                    }
                    (None, Some(_)) => return HttpStatus::CONFLICT.into_response(),
                    _ => {}
                }
                let sha = format!("sha-{}", state.next_sha.fetch_add(1, Ordering::SeqCst));
                files.insert(
                    path.to_owned(),
                    MockFile {
                        content: String::from_utf8(content).unwrap(),
                        sha,
                    },
                );
                Json(serde_json::json!({"content": {"path": path}})).into_response()
            }
            Method::DELETE => {
                let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&body) else {
                    return HttpStatus::BAD_REQUEST.into_response();
                };
                let Some(expected_sha) = payload.get("sha").and_then(serde_json::Value::as_str)
                else {
                    return HttpStatus::BAD_REQUEST.into_response();
                };
                let mut files = state.files.lock().await;
                match files.get(path) {
                    Some(existing) if existing.sha == expected_sha => {
                        files.remove(path);
                        HttpStatus::OK.into_response()
                    }
                    _ => HttpStatus::CONFLICT.into_response(),
                }
            }
            _ => HttpStatus::METHOD_NOT_ALLOWED.into_response(),
        }
    }

    async fn mock_service() -> (RepoMemoryService, MockGithub, tokio::task::JoinHandle<()>) {
        let state = MockGithub::default();
        let app = Router::new()
            .fallback(any(mock_github))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let service = RepoMemoryService::with_api_base(
            SecretString::from("test-token"),
            vec!["example/project".into()],
            &base,
        )
        .unwrap();
        (service, state, task)
    }

    #[test]
    fn markdown_entry_round_trips_frontmatter_and_body() {
        let entry = RepoMemoryEntry {
            repo: "example/project".into(),
            path: "docs/README.md".into(),
            timestamp: "2026-12-13T21:00:00Z".into(),
            expires_at: Some("2027-01-01T00:00:00Z".into()),
            citation: Some("PR #42".into()),
            agent_id: "test-agent".into(),
            version: 3,
            status: None,
            content: "# Decision\n\nKeep this exact body.\n".into(),
        };

        let markdown = format_entry(&entry).unwrap();
        assert!(markdown.starts_with("---\n"));
        assert_eq!(parse_entry(&markdown).unwrap(), entry);
    }

    #[test]
    fn repository_and_memory_paths_reject_traversal() {
        assert!(validate_repository("owner/repo").is_ok());
        assert!(validate_repository("owner/repo/extra").is_err());
        assert!(validate_memory_path("docs/README.md").is_ok());
        assert!(validate_memory_path("../secret.md").is_err());
        assert!(validate_memory_path("/absolute.md").is_err());
    }

    #[test]
    fn repository_memory_storage_path_does_not_expose_user_path() {
        let path = storage_path("docs/README.md");
        assert!(path.starts_with(".ai-memory/repo-memory/"));
        assert!(path.ends_with(".md"));
        assert!(!path.contains("README"));
    }

    #[tokio::test]
    async fn github_store_creates_versions_filters_expiry_and_deletes() {
        let (service, state, task) = mock_service().await;
        let first = service
            .set_entry(
                "example/project",
                "docs/README.md",
                "# Initial decision".into(),
                "test-agent".into(),
                Some("https://github.com/example/project/pull/42".into()),
                None,
            )
            .await
            .unwrap();
        assert_eq!(first.version, 1);
        assert_eq!(
            service.list_entries("example/project").await.unwrap(),
            vec![first]
        );

        let updated = service
            .set_entry(
                "example/project",
                "docs/README.md",
                "# Updated decision".into(),
                "test-agent".into(),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(updated.version, 2);
        assert_eq!(
            service
                .get_entry("example/project", "docs/README.md")
                .await
                .unwrap(),
            Some(updated)
        );

        service
            .set_entry(
                "example/project",
                "docs/expired.md",
                "Expired note".into(),
                "test-agent".into(),
                None,
                Some("2000-01-01T00:00:00Z".into()),
            )
            .await
            .unwrap();
        assert_eq!(
            service.list_entries("example/project").await.unwrap().len(),
            1
        );
        assert_eq!(service.expire_all().await.unwrap(), 1);
        let expired = service
            .read_file("example/project", "docs/expired.md")
            .await
            .unwrap()
            .unwrap()
            .0;
        assert_eq!(expired.status.as_deref(), Some("expired"));
        assert_eq!(expired.version, 2);

        assert!(
            service
                .delete_entry("example/project", "docs/README.md")
                .await
                .unwrap()
        );
        assert!(
            service
                .get_entry("example/project", "docs/README.md")
                .await
                .unwrap()
                .is_none()
        );
        assert!(state.saw_bearer_token.load(Ordering::SeqCst));
        task.abort();
    }

    #[tokio::test]
    async fn github_store_reports_concurrent_write_conflicts() {
        let (service, state, task) = mock_service().await;
        service
            .set_entry(
                "example/project",
                "docs/README.md",
                "Initial".into(),
                "test-agent".into(),
                None,
                None,
            )
            .await
            .unwrap();
        state.force_conflict.store(true, Ordering::SeqCst);

        let error = service
            .set_entry(
                "example/project",
                "docs/README.md",
                "Concurrent update".into(),
                "test-agent".into(),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(error, RepoMemoryError::Conflict));
        task.abort();
    }

    #[tokio::test]
    async fn github_store_preserves_validation_errors_instead_of_reporting_conflicts() {
        let (service, state, task) = mock_service().await;
        state.force_validation_error.store(true, Ordering::SeqCst);

        let error = service
            .set_entry(
                "example/project",
                "docs/README.md",
                "Entry".into(),
                "test-agent".into(),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            RepoMemoryError::GitHubStatus(StatusCode::UNPROCESSABLE_ENTITY)
        ));
        task.abort();
    }

    #[tokio::test]
    async fn github_store_refuses_repositories_outside_the_allowlist() {
        let (service, _state, task) = mock_service().await;
        let error = service.list_entries("other/repo").await.unwrap_err();
        assert!(matches!(error, RepoMemoryError::RepositoryNotAllowed(_)));
        task.abort();
    }
}
