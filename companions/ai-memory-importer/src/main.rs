use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use ai_memory_client::sanitize_external_text;
use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;
use walkdir::WalkDir;

mod agentmemory;
mod claude_mem;
mod document;
mod mcp;
#[cfg(test)]
mod test_http;
mod xlsx_dates;

const IMPORT_VERSION: &str = "omc-wiki-v1";
const CONVERSATION_IMPORT_VERSION: &str = "external-conversation-v1";
const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:49374";
/// Whether sending the bearer to `server_url` would put it on the wire in the
/// clear.
///
/// `http` to loopback stays on this machine and is a normal single-host setup.
/// Anything else carries the token in plaintext, which `SECURITY.md` tells
/// operators to avoid behind a TLS reverse proxy. This companion warns rather
/// than refuses, matching the relay (#2324): an operator may have a trusted
/// network path, and the token may be one they minted for it.
pub fn cleartext_bearer_risk(server_url: &str) -> bool {
    let Ok(url) = Url::parse(server_url) else {
        return false;
    };
    if url.scheme() != "http" {
        return false;
    }
    match url.host() {
        Some(url::Host::Domain(domain)) => {
            let lower = domain.to_ascii_lowercase();
            !(lower == "localhost"
                || lower
                    .strip_suffix(".localhost")
                    .is_some_and(|label| !label.is_empty()))
        }
        Some(url::Host::Ipv4(ip)) => !ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => !std::net::IpAddr::V6(ip).to_canonical().is_loopback(),
        None => false,
    }
}

/// The CLI records its root bearer at `<data_dir>/auth-tokens/default`
/// (`[auth].bearer_token_file`). The importer mirrors that file location so an
/// operator who already ran `ai-memory init`/`auth enable` does not have to
/// copy the token into `AI_MEMORY_AUTH_TOKEN` by hand (#2671).
const ROOT_TOKEN_RELATIVE: &str = "auth-tokens/default";

/// Where the bearer token may come from, shared by every import subcommand.
#[derive(clap::Args, Debug, Clone, Default)]
pub(crate) struct AuthArgs {
    /// Read the bearer token from this file instead of `AI_MEMORY_AUTH_TOKEN`.
    #[arg(long, value_name = "PATH")]
    pub(crate) auth_token_file: Option<PathBuf>,
    /// ai-memory data directory. When no token is given another way, its
    /// `auth-tokens/default` file (the CLI's stored root credential) is used.
    #[arg(long, value_name = "PATH")]
    pub(crate) data_dir: Option<PathBuf>,
}

/// Resolve the bearer token, mirroring the CLI's stored-credential convention
/// without pulling in the server config stack (#2671).
///
/// Precedence, first non-empty wins:
///   1. `AI_MEMORY_AUTH_TOKEN` (explicit, back-compatible)
///   2. `--auth-token-file <PATH>` (an explicit file)
///   3. `<--data-dir>/auth-tokens/default` (the CLI's root-token location)
///
/// A path given explicitly (`--auth-token-file`) that cannot be read, or that
/// is empty, is an error. The default data-dir token file simply being absent
/// falls through to "no token" so a dry run or an anonymous server still works.
fn resolve_auth_token(
    env_token: Option<String>,
    auth_token_file: Option<&Path>,
    data_dir: Option<&Path>,
) -> Result<Option<String>> {
    if let Some(token) = env_token
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
    {
        return Ok(Some(token));
    }
    if let Some(path) = auth_token_file {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("reading --auth-token-file {}", path.display()))?;
        let token = raw.trim().to_owned();
        if token.is_empty() {
            bail!("--auth-token-file {} is empty", path.display());
        }
        return Ok(Some(token));
    }
    if let Some(dir) = data_dir {
        let path = dir.join(ROOT_TOKEN_RELATIVE);
        match fs::read_to_string(&path) {
            Ok(raw) => {
                let token = raw.trim().to_owned();
                if !token.is_empty() {
                    return Ok(Some(token));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        }
    }
    Ok(None)
}

const EXTERNAL_IMPORT_AGENT: &str = "external-import";
const EXTERNAL_IMPORT_EXTENSION: &str = "ai-memory-importer";
const MAX_CONVERSATION_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Upper bound on one OMC wiki `.md` page read. The sibling read paths all
/// cap first (conversation file, document source, vault file, export); the
/// OMC walk was the one read that buffered the whole file.
const MAX_OMC_PAGE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CONVERSATION_MESSAGES: usize = 1_000;
const MAX_HOOK_BATCH_ITEMS: usize = 256;
const MAX_RFC3339_TIMESTAMP_BYTES: usize = 64;
const MAX_USER_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_EXTENSION_MESSAGE_BYTES: usize = 2_000;
const MAX_CONVERSATION_TOTAL_BYTES: usize = 1024 * 1024;
const MAX_MESSAGE_AUTHOR_BYTES: usize = 128;

#[derive(Parser, Debug)]
#[command(author, version, about = "Optional ai-memory import companion")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Import an oh-my-claudecode / OMC flat markdown wiki directory.
    OmcWiki(OmcArgs),
    /// Replay a generic external conversation through ai-memory's hook API.
    ExternalConversation(ConversationArgs),
    /// Import the Obsidian vault agentmemory's `obsidian-export` writes.
    AgentmemoryVault(agentmemory::vault::VaultArgs),
    /// Import an agentmemory `ExportData` JSON file.
    AgentmemoryExport(agentmemory::export::ExportArgs),
    /// Import observations and session summaries from claude-mem's SQLite store.
    ClaudeMem(claude_mem::ClaudeMemArgs),
    /// Extract one bounded local document into an attributed wiki page.
    Document(document::DocumentArgs),
}

#[derive(Parser, Debug, Clone)]
struct OmcArgs {
    #[arg(long)]
    dir: PathBuf,
    #[arg(long)]
    workspace: Option<String>,
    #[arg(long)]
    project: Option<String>,
    #[arg(long, env = "AI_MEMORY_SERVER_URL", default_value = DEFAULT_SERVER_URL)]
    server_url: String,
    #[command(flatten)]
    auth: AuthArgs,
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    manifest_out: Option<PathBuf>,
    #[arg(long)]
    create_destination: bool,
    #[arg(long)]
    overwrite: bool,
    #[arg(long)]
    include_session_logs: bool,
    #[arg(long)]
    show_body: bool,
    #[arg(long)]
    pinned: bool,
}

#[derive(Parser, Debug, Clone)]
struct ConversationArgs {
    /// JSON file containing the generic conversation envelope, or `-` for stdin.
    #[arg(long)]
    file: PathBuf,
    /// Explicit destination workspace. The project comes from the envelope.
    #[arg(long)]
    workspace: Option<String>,
    #[arg(long, env = "AI_MEMORY_SERVER_URL", default_value = DEFAULT_SERVER_URL)]
    server_url: String,
    #[command(flatten)]
    auth: AuthArgs,
    /// Perform the replay. Without this flag the command only prints a plan.
    #[arg(long)]
    apply: bool,
    /// Durable replay manifest. Required with --apply.
    #[arg(long)]
    manifest_out: Option<PathBuf>,
    /// Permit the hook router to create a missing destination scope.
    #[arg(long)]
    create_destination: bool,
    /// Include sanitized message bodies in dry-run output.
    #[arg(long)]
    show_body: bool,
    /// Skip automatic SessionEnd handoff creation (`auto_handoff=0`).
    #[arg(long)]
    no_handoff: bool,
    /// Skip LLM consolidation for this import (`consolidate=0`). Use on a
    /// timer that re-imports a growing conversation so it does not requeue
    /// consolidation of the whole session on every run; run once without the
    /// flag to consolidate the final transcript (#2672).
    #[arg(long)]
    no_consolidate: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationEnvelope {
    project: String,
    source: String,
    session_id: String,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    ended_at: Option<String>,
    messages: Vec<ConversationMessage>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationMessage {
    role: ConversationRole,
    content: String,
    #[serde(default)]
    occurred_at: Option<String>,
    /// Display-only speaker label (#2681). It is untrusted text rendered into
    /// the message, never an auth principal or `pages.author_id`.
    #[serde(default)]
    author: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum ConversationRole {
    System,
    User,
    Assistant,
}

impl ConversationRole {
    const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct PlannedHookEvent {
    index: usize,
    event: String,
    role: Option<ConversationRole>,
    ingest_key: String,
    url: String,
    body: serde_json::Value,
}

#[derive(Debug, Clone)]
struct ConversationPlan {
    source_path: String,
    source_sha256: String,
    source: String,
    external_session_id: String,
    stable_session_id: String,
    transcript_sha256: String,
    workspace: String,
    project: String,
    truncated_messages: usize,
    events: Vec<PlannedHookEvent>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum ConversationManifestStatus {
    Planned,
    Imported,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
struct ConversationManifest {
    import_version: String,
    source_path: String,
    source_sha256: String,
    source: String,
    external_session_id: String,
    stable_session_id: String,
    transcript_sha256: String,
    workspace: String,
    project: String,
    planned_events: usize,
    truncated_messages: usize,
    accepted_events: usize,
    /// Count of each terminal server outcome across every acknowledged batch
    /// (e.g. `stored`, `replayed`, `dropped_policy`). Empty against a server
    /// too old to report per-index outcomes. `accepted_events` counts every
    /// acknowledged delivery, including ones the server then dropped by policy;
    /// this map is what reveals those drops.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    outcomes: BTreeMap<String, usize>,
    status: ConversationManifestStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone)]
struct PlannedPage {
    source_path: String,
    source_sha256: String,
    destination_path: String,
    request: WritePageRequest,
}

#[derive(Debug, Serialize, Clone)]
struct ManifestEntry {
    import_version: String,
    source_path: String,
    source_sha256: String,
    destination_path: String,
    status: ManifestStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    page_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum ManifestStatus {
    Planned,
    Written,
    Failed,
}

#[derive(Debug, Serialize, Clone)]
struct Manifest {
    import_version: String,
    entries: Vec<ManifestEntry>,
}

#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
struct WritePageRequest {
    workspace: String,
    project: String,
    path: String,
    body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    tier: String,
    tags: Vec<String>,
    pinned: bool,
}

#[derive(Debug, Deserialize)]
struct WritePageResponse {
    page_id: String,
    path: String,
    checkpoint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PageListItem {
    path: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum PageListBody {
    Bare(Vec<PageListItem>),
    Wrapped { pages: Vec<PageListItem> },
}

impl PageListBody {
    fn into_pages(self) -> Vec<PageListItem> {
        match self {
            Self::Bare(pages) | Self::Wrapped { pages } => pages,
        }
    }
}

#[derive(Debug, Serialize)]
struct HookBatchItem {
    url: String,
    body: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct HookBatchAck {
    accepted: usize,
    #[serde(default)]
    accepted_indices: Option<Vec<usize>>,
    #[serde(default)]
    failed_index: Option<usize>,
    /// Per-index terminal outcome from servers new enough to report it. An
    /// older server omits it, leaving this empty. Only the `outcome` string is
    /// read; the index is ignored here because the importer aggregates by
    /// outcome, not by position.
    #[serde(default)]
    results: Vec<HookBatchItemResult>,
}

#[derive(Debug, Deserialize)]
struct HookBatchItemResult {
    outcome: String,
}

struct HookBatchDelivery {
    status: StatusCode,
    ack: HookBatchAck,
}

impl HookBatchAck {
    fn record_outcomes(&self, counts: &mut BTreeMap<String, usize>) {
        for result in &self.results {
            *counts.entry(result.outcome.clone()).or_default() += 1;
        }
    }

    fn accepted_count(&self) -> usize {
        self.accepted_indices
            .as_ref()
            .map_or(self.accepted, Vec::len)
    }

    fn accepted_every_event(&self, expected: usize) -> bool {
        if self.failed_index.is_some() {
            return false;
        }
        match &self.accepted_indices {
            Some(indices) => indices.iter().copied().eq(0..expected),
            None => self.accepted == expected,
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Commands::OmcWiki(args) => run_omc(args).await,
        Commands::ExternalConversation(args) => run_conversation(args).await,
        Commands::AgentmemoryVault(args) => agentmemory::vault::run(args).await,
        Commands::AgentmemoryExport(args) => agentmemory::export::run(args).await,
        Commands::ClaudeMem(args) => claude_mem::run(args).await,
        Commands::Document(args) => document::run(args).await,
    }
}

async fn run_conversation(args: ConversationArgs) -> Result<()> {
    run_conversation_with_stdin(args, io::stdin()).await
}

async fn run_conversation_with_stdin<R: io::Read>(args: ConversationArgs, stdin: R) -> Result<()> {
    if args.apply {
        if args
            .workspace
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
        {
            bail!("--apply requires explicit --workspace");
        }
        if args.manifest_out.is_none() {
            bail!("--apply requires --manifest-out <path>");
        }
    }

    if args.file != Path::new("-") {
        validate_manifest_destination(args.manifest_out.as_deref(), &[&args.file])?;
    }
    let workspace = args
        .workspace
        .clone()
        .unwrap_or_else(|| "DRY-RUN-WORKSPACE".into());
    // Parse, bound, validate, and sanitize the entire source before creating an
    // HTTP client or writing a manifest. A malformed/hostile source therefore
    // cannot produce a partial import.
    let plan = plan_external_conversation_with_options(
        &args.file,
        &workspace,
        &args.server_url,
        args.no_handoff,
        args.no_consolidate,
        stdin,
    )?;
    let mut manifest = conversation_manifest(&plan);

    if !args.apply {
        if args.show_body {
            for event in &plan.events {
                println!(
                    "--- event {}: {} ({}) ---\n{}",
                    event.index,
                    event.event,
                    event.role.map_or("lifecycle", ConversationRole::as_str),
                    serde_json::to_string_pretty(&event.body)?
                );
            }
        }
        if let Some(path) = &args.manifest_out {
            write_conversation_manifest(path, &manifest)?;
        } else {
            println!(
                "dry-run: planned {} ordered hook events ({} truncated messages); no HTTP writes performed",
                plan.events.len(),
                plan.truncated_messages,
            );
            println!(
                "{}:{} -> {}/{} (stable session {})",
                plan.source,
                plan.external_session_id,
                plan.workspace,
                plan.project,
                plan.stable_session_id
            );
        }
        return Ok(());
    }

    let manifest_path = args.manifest_out.as_ref().unwrap();
    write_conversation_manifest(manifest_path, &manifest)?;
    let client = ImportClient::connect(
        &args.server_url,
        args.auth.auth_token_file.as_deref(),
        args.auth.data_dir.as_deref(),
    )?;
    if let Err(error) = client
        .preflight_project(&plan.workspace, &plan.project, args.create_destination)
        .await
    {
        manifest.status = ConversationManifestStatus::Failed;
        manifest.error = Some(error.to_string());
        write_conversation_manifest(manifest_path, &manifest)?;
        return Err(error);
    }

    let mut accepted_total = 0usize;
    for (chunk_idx, chunk) in plan.events.chunks(MAX_HOOK_BATCH_ITEMS).enumerate() {
        let chunk_offset = chunk_idx * MAX_HOOK_BATCH_ITEMS;
        let delivery = match client.post_hook_batch(chunk).await {
            Ok(delivery) => delivery,
            Err(error) => {
                manifest.accepted_events = accepted_total;
                manifest.status = ConversationManifestStatus::Failed;
                manifest.error = Some(error.to_string());
                write_conversation_manifest(manifest_path, &manifest)?;
                return Err(error);
            }
        };
        let ack = delivery.ack;
        ack.record_outcomes(&mut manifest.outcomes);
        accepted_total += ack.accepted_count();
        manifest.accepted_events = accepted_total;
        if !delivery.status.is_success() || !ack.accepted_every_event(chunk.len()) {
            let failed_index = ack.failed_index.map(|index| chunk_offset + index);
            manifest.status = ConversationManifestStatus::Failed;
            manifest.error = Some(format!(
                "hook batch returned HTTP {} and accepted {} of {} events; failed_index={:?}; rerun the same source to resume safely",
                delivery.status,
                manifest.accepted_events,
                plan.events.len(),
                failed_index
            ));
            write_conversation_manifest(manifest_path, &manifest)?;
            bail!(manifest.error.clone().unwrap());
        }
    }
    manifest.status = ConversationManifestStatus::Imported;
    write_conversation_manifest(manifest_path, &manifest)?;
    println!(
        "import complete: replayed {} events into {}/{} as session {}",
        plan.events.len(),
        plan.workspace,
        plan.project,
        plan.stable_session_id
    );
    print_hook_outcomes(&manifest.outcomes);
    Ok(())
}

fn print_hook_outcomes(outcomes: &BTreeMap<String, usize>) {
    if !outcomes.is_empty() {
        let breakdown = outcomes
            .iter()
            .map(|(outcome, count)| format!("{}={count}", mcp::preview(outcome)))
            .collect::<Vec<_>>()
            .join(" ");
        println!("  server outcomes: {breakdown}");
        let dropped: usize = outcomes
            .iter()
            .filter(|(outcome, _)| outcome.starts_with("dropped"))
            .map(|(_, count)| *count)
            .sum();
        if dropped > 0 {
            let reason = if outcomes.get("dropped_policy") == Some(&dropped) {
                "server policy"
            } else {
                "the server"
            };
            println!(
                "  warning: {dropped} event(s) were acknowledged but dropped by {reason} and not stored"
            );
        }
    }
}

async fn run_omc(args: OmcArgs) -> Result<()> {
    if args.apply {
        if args
            .workspace
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
            || args.project.as_deref().is_none_or(|s| s.trim().is_empty())
        {
            bail!("--apply requires explicit --workspace and --project");
        }
        if args.manifest_out.is_none() {
            bail!("--apply requires --manifest-out <path>");
        }
    }
    let workspace = args
        .workspace
        .clone()
        .unwrap_or_else(|| "DRY-RUN-WORKSPACE".into());
    let project = args
        .project
        .clone()
        .unwrap_or_else(|| "DRY-RUN-PROJECT".into());
    let planned = plan_omc_wiki(
        &args.dir,
        &workspace,
        &project,
        args.include_session_logs,
        args.pinned,
        args.manifest_out.as_deref(),
    )?;
    let mut entries: Vec<_> = planned.iter().map(planned_entry).collect();

    if !args.apply {
        if args.show_body {
            for page in &planned {
                println!(
                    "--- {} -> {} ---\n{}",
                    page.source_path, page.destination_path, page.request.body
                );
            }
        }
        if let Some(path) = &args.manifest_out {
            write_manifest(path, &entries)?;
        } else {
            println!(
                "dry-run: planned {} writes; no HTTP writes performed",
                planned.len()
            );
            for page in &planned {
                println!("{} -> {}", page.source_path, page.destination_path);
            }
        }
        return Ok(());
    }

    let manifest_path = args.manifest_out.as_ref().unwrap();
    write_manifest(manifest_path, &entries)?;

    let client = ImportClient::connect(
        &args.server_url,
        args.auth.auth_token_file.as_deref(),
        args.auth.data_dir.as_deref(),
    )?;
    let destination_exists = client
        .preflight_project(&workspace, &project, args.create_destination)
        .await?;
    if !args.overwrite && destination_exists {
        let existing = client.existing_paths(&workspace, &project).await?;
        let conflicts: Vec<_> = planned
            .iter()
            .filter(|p| existing.contains_key(&p.destination_path))
            .collect();
        if !conflicts.is_empty() {
            bail!(
                "destination already has {} planned path(s); rerun with --overwrite to replace",
                conflicts.len()
            );
        }
    }

    for (idx, page) in planned.iter().enumerate() {
        if !args.overwrite
            && client
                .page_exists(&workspace, &project, &page.destination_path)
                .await?
        {
            entries[idx].status = ManifestStatus::Failed;
            entries[idx].error = Some("destination page appeared before write; aborting".into());
            write_manifest(manifest_path, &entries)?;
            bail!(
                "destination page appeared before write {}; completed {} writes",
                page.destination_path,
                idx
            );
        }
        match client.write_page(&page.request).await {
            Ok(resp) => {
                entries[idx].status = ManifestStatus::Written;
                entries[idx].page_id = Some(resp.page_id);
                entries[idx].path = Some(resp.path);
                entries[idx].checkpoint = resp.checkpoint;
                write_manifest(manifest_path, &entries)?;
            }
            Err(err) => {
                entries[idx].status = ManifestStatus::Failed;
                entries[idx].error = Some(err.to_string());
                write_manifest(manifest_path, &entries)?;
                bail!("live write failed after {} completed writes: {err}", idx);
            }
        }
    }
    println!(
        "import complete: wrote {} pages",
        entries
            .iter()
            .filter(|e| e.status == ManifestStatus::Written)
            .count()
    );
    Ok(())
}

#[cfg(test)]
fn plan_external_conversation(
    file: &Path,
    workspace: &str,
    server_url: &str,
) -> Result<ConversationPlan> {
    plan_external_conversation_with_options(file, workspace, server_url, false, false, io::empty())
}

fn plan_external_conversation_with_options<R: io::Read>(
    file: &Path,
    workspace: &str,
    server_url: &str,
    no_handoff: bool,
    no_consolidate: bool,
    stdin: R,
) -> Result<ConversationPlan> {
    validate_label(workspace, "workspace", 128)?;
    ai_memory_client::reject_sensitive(&serde_json::json!([
        workspace,
        server_url,
        file.to_string_lossy().as_ref()
    ]))?;
    let bytes = if file == Path::new("-") {
        let mut buf = Vec::new();
        stdin
            .take(MAX_CONVERSATION_FILE_BYTES + 1)
            .read_to_end(&mut buf)
            .context("read conversation source from stdin")?;
        if buf.len() as u64 > MAX_CONVERSATION_FILE_BYTES {
            bail!(
                "conversation stdin exceeds {MAX_CONVERSATION_FILE_BYTES} bytes; maximum is {MAX_CONVERSATION_FILE_BYTES}"
            );
        }
        buf
    } else {
        let metadata = fs::metadata(file)
            .with_context(|| format!("read conversation source {}", file.display()))?;
        if !metadata.is_file() {
            bail!("--file must be a regular file or '-' for stdin");
        }
        if metadata.len() > MAX_CONVERSATION_FILE_BYTES {
            bail!(
                "conversation file is {} bytes; maximum is {MAX_CONVERSATION_FILE_BYTES}",
                metadata.len()
            );
        }
        fs::read(file).with_context(|| format!("read {}", file.display()))?
    };
    let source_sha256 = sha256_hex(&bytes);
    let mut envelope: ConversationEnvelope = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow!("parse generic conversation JSON: invalid schema"))?;

    ai_memory_client::reject_sensitive(&serde_json::json!({
        "project": envelope.project, "source": envelope.source, "session_id": envelope.session_id,
    }))?;
    envelope.project = validate_label(&envelope.project, "project", 128)?.to_owned();
    envelope.source = validate_source_name(&envelope.source)?.to_owned();
    if envelope.session_id.len() > 256 || envelope.session_id.chars().any(char::is_control) {
        bail!("session_id must be bounded and free of control characters");
    }
    validate_label(&envelope.session_id, "session_id", 256)?;
    envelope.started_at = envelope
        .started_at
        .as_deref()
        .map(|raw| validate_rfc3339_timestamp(raw, "started_at"))
        .transpose()?;
    envelope.ended_at = envelope
        .ended_at
        .as_deref()
        .map(|raw| validate_rfc3339_timestamp(raw, "ended_at"))
        .transpose()?;
    if envelope.messages.is_empty() {
        bail!("conversation must contain at least one message");
    }
    if envelope.messages.len() > MAX_CONVERSATION_MESSAGES {
        bail!(
            "conversation has {} messages; maximum is {MAX_CONVERSATION_MESSAGES}",
            envelope.messages.len()
        );
    }

    let mut total_bytes = 0usize;
    let mut user_messages = 0usize;
    let mut truncated_messages = 0usize;
    for (index, message) in envelope.messages.iter_mut().enumerate() {
        message.occurred_at = message
            .occurred_at
            .as_deref()
            .map(|raw| validate_rfc3339_timestamp(raw, &format!("messages[{index}].occurred_at")))
            .transpose()?;
        total_bytes = total_bytes
            .checked_add(message.content.len())
            .ok_or_else(|| anyhow!("conversation content size overflow"))?;
        if total_bytes > MAX_CONVERSATION_TOTAL_BYTES {
            bail!(
                "conversation content is {total_bytes} bytes; maximum is {MAX_CONVERSATION_TOTAL_BYTES}"
            );
        }
        message.content = sanitize_external_text(&message.content);
        // Checked before the author prefix too, so a label never stands in
        // for missing content.
        if message.content.trim().is_empty() {
            bail!("message {index} is empty after sanitization");
        }
        // The server keeps only an observation's title and body, so the author
        // travels in the message text. Without one the text, its ingest key and
        // the transcript fingerprint stay byte-identical to earlier imports.
        if let Some(author) = message.author.as_deref() {
            let author = validate_message_author(author, index)?;
            message.content = format!("{author}: {}", message.content);
        }
        let per_event_cap = if message.role == ConversationRole::User {
            MAX_USER_MESSAGE_BYTES
        } else {
            MAX_EXTENSION_MESSAGE_BYTES
        };
        if message.content.len() > per_event_cap {
            message.content = truncate_utf8(&message.content, per_event_cap);
            truncated_messages += 1;
        }
        if message.content.trim().is_empty() {
            bail!("message {index} is empty after sanitization");
        }
        if message.role == ConversationRole::User {
            user_messages += 1;
        }
    }
    if user_messages == 0 {
        bail!("conversation must contain at least one user message");
    }

    let stable_session_id = stable_external_session_id(
        workspace,
        &envelope.project,
        &envelope.source,
        &envelope.session_id,
    );
    let transcript_sha256 = conversation_fingerprint(&envelope);
    let mut events = Vec::with_capacity(envelope.messages.len() + 2);
    let mut start_body = serde_json::json!({
        "session_id": stable_session_id,
        "model": truncate_utf8(&format!("external:{}", envelope.source), 160),
        "external_source": envelope.source,
        "external_session_id": envelope.session_id,
    });
    if let Some(started_at) = &envelope.started_at {
        start_body["occurred_at"] = serde_json::Value::String(started_at.clone());
    }
    events.push(planned_hook_event_with_options(
        server_url,
        workspace,
        &envelope.project,
        &stable_session_id,
        0,
        "session-start",
        None,
        None,
        start_body,
        no_handoff,
        no_consolidate,
    )?);

    for (message_index, message) in envelope.messages.iter().enumerate() {
        let event_index = message_index + 1;
        let (event, source_event, mut body) = match message.role {
            ConversationRole::User => (
                "user-prompt",
                None,
                serde_json::json!({
                    "session_id": stable_session_id,
                    "prompt": message.content,
                    "external_source": envelope.source,
                    "external_role": message.role.as_str(),
                }),
            ),
            ConversationRole::Assistant | ConversationRole::System => {
                let source_event = format!("{}-message", message.role.as_str());
                let title = first_line_title(&message.content, message.role);
                (
                    if message.role == ConversationRole::Assistant {
                        "external.assistant-message"
                    } else {
                        "external.system-message"
                    },
                    Some(source_event),
                    serde_json::json!({
                        "session_id": stable_session_id,
                        "title": title,
                        "message": message.content,
                        "external_source": envelope.source,
                        "external_role": message.role.as_str(),
                    }),
                )
            }
        };
        if let Some(occurred_at) = &message.occurred_at {
            body["occurred_at"] = serde_json::Value::String(occurred_at.clone());
        }
        events.push(planned_hook_event_with_options(
            server_url,
            workspace,
            &envelope.project,
            &stable_session_id,
            event_index,
            event,
            Some(message.role),
            source_event.as_deref(),
            body,
            no_handoff,
            no_consolidate,
        )?);
    }

    let end_index = envelope.messages.len() + 1;
    let mut end_body = serde_json::json!({
        "session_id": stable_session_id,
        "external_source": envelope.source,
        "external_session_id": envelope.session_id,
        "transcript_sha256": transcript_sha256,
    });
    if let Some(ended_at) = &envelope.ended_at {
        end_body["occurred_at"] = serde_json::Value::String(ended_at.clone());
    }
    events.push(planned_hook_event_with_options(
        server_url,
        workspace,
        &envelope.project,
        &stable_session_id,
        end_index,
        "session-end",
        None,
        None,
        end_body,
        no_handoff,
        no_consolidate,
    )?);

    Ok(ConversationPlan {
        source_path: file.to_string_lossy().into_owned(),
        source_sha256,
        source: envelope.source,
        external_session_id: envelope.session_id,
        stable_session_id,
        transcript_sha256,
        workspace: workspace.to_owned(),
        project: envelope.project,
        truncated_messages,
        events,
    })
}

#[allow(clippy::too_many_arguments)]
fn planned_hook_event(
    server_url: &str,
    workspace: &str,
    project: &str,
    stable_session_id: &str,
    index: usize,
    event: &str,
    role: Option<ConversationRole>,
    source_event: Option<&str>,
    body: serde_json::Value,
) -> Result<PlannedHookEvent> {
    planned_hook_event_with_options(
        server_url,
        workspace,
        project,
        stable_session_id,
        index,
        event,
        role,
        source_event,
        body,
        false,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn planned_hook_event_with_options(
    server_url: &str,
    workspace: &str,
    project: &str,
    stable_session_id: &str,
    index: usize,
    event: &str,
    role: Option<ConversationRole>,
    source_event: Option<&str>,
    mut body: serde_json::Value,
    no_handoff: bool,
    no_consolidate: bool,
) -> Result<PlannedHookEvent> {
    ai_memory_client::reject_sensitive(
        &serde_json::json!({"session_id": stable_session_id, "event": event, "source_event": source_event}),
    )?;
    if let Some(id) = body.get("session_id") {
        ai_memory_client::reject_sensitive(id)?;
    }
    if let Some(at) = body.get("occurred_at") {
        ai_memory_client::reject_sensitive(at)?;
    }
    ai_memory_client::sanitize_external_value(&mut body)?;
    ai_memory_client::check_body(&body)?;
    // Keep `ingest_key` deterministic over `(session_id, index, role, sanitized_content)`
    // without `occurred_at`, so periodic timer re-runs over a growing chat stay
    // idempotent on existing prefix events and trigger `ReEnd` only when new
    // messages arrive.
    let mut identity_body = body.clone();
    if let Some(fields) = identity_body.as_object_mut() {
        fields.remove("occurred_at");
    }
    let body_bytes = serde_json::to_vec(&identity_body)?;
    let ingest_key = event_ingest_key(stable_session_id, index, event, &body_bytes);
    let url = build_hook_url(
        server_url,
        event,
        workspace,
        project,
        stable_session_id,
        &ingest_key,
        source_event,
        no_handoff,
        no_consolidate,
    )?;
    ai_memory_client::reject_sensitive(&serde_json::json!(url))?;
    Ok(PlannedHookEvent {
        index,
        event: event.to_owned(),
        role,
        ingest_key,
        url,
        body,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_hook_url(
    server_url: &str,
    event: &str,
    workspace: &str,
    project: &str,
    stable_session_id: &str,
    ingest_key: &str,
    source_event: Option<&str>,
    no_handoff: bool,
    no_consolidate: bool,
) -> Result<String> {
    let mut url = Url::parse(server_url).context("invalid --server-url")?;
    let base = url.path().trim_end_matches('/');
    url.set_path(&format!("{base}/hook"));
    url.set_fragment(None);
    url.set_query(None);
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("event", event)
            .append_pair("agent", EXTERNAL_IMPORT_AGENT)
            .append_pair("workspace", workspace)
            .append_pair("project", project)
            .append_pair("project_src", "marker")
            .append_pair("session_id", stable_session_id)
            .append_pair("ingest_key", ingest_key);
        if let Some(source_event) = source_event {
            query
                .append_pair("extension", EXTERNAL_IMPORT_EXTENSION)
                .append_pair("source_event", source_event);
        }
        if no_handoff {
            query.append_pair("auto_handoff", "0");
        }
        if no_consolidate {
            query.append_pair("consolidate", "0");
        }
        // External conversations are a deterministic corpus replayed by a
        // timer. Ask the server to retain these ingest keys for the session's
        // lifetime so a periodic re-import stays idempotent instead of
        // re-writing every message once the ordinary 30-day key TTL sweeps
        // them (#2626).
        query.append_pair("ingest_retain", "1");
    }
    Ok(url.into())
}

fn validate_rfc3339_timestamp(value: &str, name: &str) -> Result<String> {
    ai_memory_client::reject_sensitive(&serde_json::json!(value))?;
    if value.is_empty()
        || value.len() > MAX_RFC3339_TIMESTAMP_BYTES
        || !value.is_ascii()
        || value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        bail!("{name} must be a bounded RFC 3339 timestamp without control characters");
    }
    if !is_valid_rfc3339_datetime(value.as_bytes()) {
        bail!("{name} must be a valid RFC 3339 timestamp");
    }
    Ok(value.to_owned())
}

fn is_valid_rfc3339_datetime(bytes: &[u8]) -> bool {
    let parse_digits = |slice: &[u8]| -> Option<u32> {
        let mut value = 0u32;
        for &byte in slice {
            if !byte.is_ascii_digit() {
                return None;
            }
            value = value * 10 + u32::from(byte - b'0');
        }
        Some(value)
    };
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || !matches!(bytes[10], b'T' | b't')
    {
        return false;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return false;
    }
    let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) = (
        parse_digits(&bytes[0..4]),
        parse_digits(&bytes[5..7]),
        parse_digits(&bytes[8..10]),
        parse_digits(&bytes[11..13]),
        parse_digits(&bytes[14..16]),
        parse_digits(&bytes[17..19]),
    ) else {
        return false;
    };
    if year == 0 || !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return false;
    }
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    if !(1..=max_day).contains(&day) {
        return false;
    }
    let mut rest = &bytes[19..];
    if rest.first() == Some(&b'.') {
        rest = &rest[1..];
        let frac_len = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if !(1..=9).contains(&frac_len) {
            return false;
        }
        rest = &rest[frac_len..];
    }
    match rest {
        b"Z" | b"z" => true,
        [b'+' | b'-', h1, h2, b':', m1, m2] => {
            matches!(
                (parse_digits(&[*h1, *h2]), parse_digits(&[*m1, *m2])),
                (Some(oh), Some(om)) if oh <= 23 && om <= 59
            )
        }
        _ => false,
    }
}

fn validate_label<'a>(value: &'a str, name: &str, max_bytes: usize) -> Result<&'a str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        bail!("{name} must not be empty");
    }
    if trimmed.len() > max_bytes {
        bail!("{name} is {} bytes; maximum is {max_bytes}", trimmed.len());
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
    {
        bail!("{name} contains a control character or path separator");
    }
    Ok(trimmed)
}

/// Validate an importer-supplied message author and pass it through the
/// local sanitizer (#2681). It is a single bounded line because it is rendered
/// as a `<author>: ` prefix on the message text.
fn validate_message_author(value: &str, index: usize) -> Result<String> {
    let name = format!("messages[{index}].author");
    let trimmed = value.trim();
    if trimmed.is_empty() {
        bail!("{name} must not be empty");
    }
    if trimmed.len() > MAX_MESSAGE_AUTHOR_BYTES {
        bail!(
            "{name} is {} bytes; maximum is {MAX_MESSAGE_AUTHOR_BYTES}",
            trimmed.len()
        );
    }
    // U+2028/U+2029 are not `is_control` but still break the line, and the
    // scrub keeps them, so they would split the `<author>: ` prefix.
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        bail!("{name} must be a single line without control characters");
    }
    let sanitized = sanitize_external_text(trimmed);
    if sanitized.trim().is_empty() {
        bail!("{name} is empty after sanitization");
    }
    Ok(sanitized)
}

fn validate_source_name(value: &str) -> Result<&str> {
    let source = validate_label(value, "source", 64)?;
    if !source
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':'))
    {
        bail!("source must be an ASCII identifier using letters, digits, '.', '_', '-' or ':'");
    }
    Ok(source)
}

fn stable_external_session_id(
    workspace: &str,
    project: &str,
    source: &str,
    external_session_id: &str,
) -> String {
    let digest = sha256_parts(&[
        CONVERSATION_IMPORT_VERSION.as_bytes(),
        workspace.as_bytes(),
        project.as_bytes(),
        source.as_bytes(),
        external_session_id.as_bytes(),
    ]);
    format!("external-{}", &digest[..32])
}

fn conversation_fingerprint(envelope: &ConversationEnvelope) -> String {
    let mut hasher = Sha256::new();
    hash_part(&mut hasher, CONVERSATION_IMPORT_VERSION.as_bytes());
    hash_part(&mut hasher, envelope.project.as_bytes());
    hash_part(&mut hasher, envelope.source.as_bytes());
    hash_part(&mut hasher, envelope.session_id.as_bytes());
    for message in &envelope.messages {
        hash_part(&mut hasher, message.role.as_str().as_bytes());
        hash_part(&mut hasher, message.content.as_bytes());
    }
    hex_digest(hasher.finalize())
}

fn event_ingest_key(stable_session_id: &str, index: usize, event: &str, body: &[u8]) -> String {
    sha256_parts(&[
        CONVERSATION_IMPORT_VERSION.as_bytes(),
        stable_session_id.as_bytes(),
        index.to_string().as_bytes(),
        event.as_bytes(),
        body,
    ])
}

fn sha256_parts(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hash_part(&mut hasher, part);
    }
    hex_digest(hasher.finalize())
}

fn hash_part(hasher: &mut Sha256, part: &[u8]) {
    hasher.update(part.len().to_le_bytes());
    hasher.update(part);
}

fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn first_line_title(content: &str, role: ConversationRole) -> String {
    let first = content.lines().find(|line| !line.trim().is_empty());
    first.map_or_else(
        || format!("Imported {} message", role.as_str()),
        |line| truncate_utf8(line.trim(), 160),
    )
}

fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(start) = input[..end].rfind('[')
        && input[start..].starts_with("[REDACTED")
        && !input[start..end].contains(']')
    {
        end = start;
    }
    input[..end].to_owned()
}

fn conversation_manifest(plan: &ConversationPlan) -> ConversationManifest {
    ConversationManifest {
        import_version: CONVERSATION_IMPORT_VERSION.into(),
        source_path: plan.source_path.clone(),
        source_sha256: plan.source_sha256.clone(),
        source: plan.source.clone(),
        external_session_id: plan.external_session_id.clone(),
        stable_session_id: plan.stable_session_id.clone(),
        transcript_sha256: plan.transcript_sha256.clone(),
        workspace: plan.workspace.clone(),
        project: plan.project.clone(),
        planned_events: plan.events.len(),
        truncated_messages: plan.truncated_messages,
        accepted_events: 0,
        outcomes: BTreeMap::new(),
        status: ConversationManifestStatus::Planned,
        error: None,
    }
}

fn write_conversation_manifest(path: &Path, manifest: &ConversationManifest) -> Result<()> {
    atomic_write(path, serde_json::to_string_pretty(manifest)?.as_bytes())
        .with_context(|| format!("write conversation manifest {}", path.display()))
}

fn planned_entry(page: &PlannedPage) -> ManifestEntry {
    ManifestEntry {
        import_version: IMPORT_VERSION.into(),
        source_path: page.source_path.clone(),
        source_sha256: page.source_sha256.clone(),
        destination_path: page.destination_path.clone(),
        status: ManifestStatus::Planned,
        page_id: None,
        path: None,
        checkpoint: None,
        error: None,
    }
}

fn write_manifest(path: &Path, entries: &[ManifestEntry]) -> Result<()> {
    let manifest = Manifest {
        import_version: IMPORT_VERSION.into(),
        entries: entries.to_vec(),
    };
    atomic_write(path, serde_json::to_string_pretty(&manifest)?.as_bytes())
        .with_context(|| format!("write manifest {}", path.display()))
}

fn validate_manifest_destination(manifest: Option<&Path>, inputs: &[&Path]) -> Result<()> {
    // A fresh output has no resolved file to compare. The atomic writer
    // validates the output directory and reports write errors.
    let destination = manifest.and_then(|path| path.canonicalize().ok());
    for input in inputs {
        reject_manifest_input(destination.as_deref(), input)?;
    }
    Ok(())
}

fn reject_manifest_input(destination: Option<&Path>, input: &Path) -> Result<()> {
    if let Some(destination) = destination
        && input
            .canonicalize()
            .is_ok_and(|source| source == destination)
    {
        bail!("--manifest-out must be different from the import input files");
    }
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent
        && !parent.exists()
    {
        bail!(
            "manifest parent directory does not exist: {}",
            parent.display()
        );
    }
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("manifest path must include a file name"))?;
    let directory = parent.unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{file_name}."))
        .suffix(".tmp")
        .tempfile_in(directory)?;
    tmp.write_all(bytes)?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|error| error.error)?;
    #[cfg(unix)]
    fs::File::open(directory)?.sync_all()?;
    Ok(())
}

/// Read one OMC wiki page with a byte cap applied to the read itself (a
/// `metadata` length races a file that grows between stat and read, the same
/// reason the API key file reader bounds the read).
fn read_capped_page(path: &Path) -> Result<String> {
    use std::io::Read as _;

    let mut buf = Vec::new();
    fs::File::open(path)
        .with_context(|| format!("read {}", path.display()))?
        .take(MAX_OMC_PAGE_BYTES + 1)
        .read_to_end(&mut buf)
        .with_context(|| format!("read {}", path.display()))?;
    if buf.len() as u64 > MAX_OMC_PAGE_BYTES {
        bail!(
            "page {} exceeds {MAX_OMC_PAGE_BYTES} bytes; maximum is {MAX_OMC_PAGE_BYTES}",
            path.display()
        );
    }
    String::from_utf8(buf).with_context(|| format!("page {} is not UTF-8", path.display()))
}

fn plan_omc_wiki(
    dir: &Path,
    workspace: &str,
    project: &str,
    include_session_logs: bool,
    pinned: bool,
    manifest_out: Option<&Path>,
) -> Result<Vec<PlannedPage>> {
    let root =
        fs::canonicalize(dir).with_context(|| format!("read source dir {}", dir.display()))?;
    if !root.is_dir() {
        bail!("--dir must be a directory");
    }
    let manifest = manifest_out.and_then(|path| path.canonicalize().ok());
    let mut planned: Vec<PlannedPage> = Vec::new();
    for entry in WalkDir::new(&root)
        .min_depth(1)
        .max_depth(1)
        .sort_by_file_name()
    {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let rel = path
            .strip_prefix(&root)?
            .to_string_lossy()
            .replace('\\', "/");
        validate_source_rel(&rel)?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow!("invalid filename"))?;
        if name == "index.md" || (!include_session_logs && name.starts_with("session-log-")) {
            continue;
        }
        reject_manifest_input(manifest.as_deref(), path)?;
        let content = read_capped_page(path)?;
        let source_sha256 = sha256_hex(content.as_bytes());
        let parsed = parse_markdown(&content)?;
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow!("invalid filename"))?;
        // Redact before slugging, as document import does, so a credential
        // in a note's file name never reaches the wiki path or git history.
        let dest = format!("omc/{}.md", slugify(&sanitize_external_text(stem)));
        validate_destination_path(&dest)?;
        planned.push(PlannedPage {
            source_path: rel,
            source_sha256,
            destination_path: dest.clone(),
            request: WritePageRequest {
                workspace: workspace.to_owned(),
                project: project.to_owned(),
                path: dest,
                body: parsed.body,
                title: parsed.title,
                kind: parsed.kind,
                tier: normalize_tier(parsed.tier.as_deref())?,
                tags: parsed.tags,
                pinned: parsed.pinned || pinned,
            },
        });
    }
    separate_shared_destinations(&mut planned)?;
    Ok(planned)
}

/// Give each page its own destination.
///
/// `slugify` keeps only ASCII letters and digits, so names such as `会議.md`
/// and `設計.md` share one slug. Those get a digest of the file name, and only
/// when they collide, so a page that has its slug to itself keeps the path an
/// earlier import wrote. Names that differ only in ASCII case or punctuation
/// are still refused.
fn separate_shared_destinations(planned: &mut [PlannedPage]) -> Result<()> {
    let mut sharing: HashMap<String, usize> = HashMap::new();
    for page in planned.iter() {
        *sharing.entry(page.destination_path.clone()).or_default() += 1;
    }
    let mut destinations: HashMap<String, String> = HashMap::new();
    for page in planned.iter_mut() {
        let lost_letters = page
            .source_path
            .chars()
            .any(|c| c.is_alphanumeric() && !c.is_ascii());
        if lost_letters && sharing[&page.destination_path] > 1 {
            let digest = sha256_hex(page.source_path.as_bytes());
            let slug = page.destination_path.trim_end_matches(".md");
            page.destination_path = format!("{slug}-{}.md", &digest[..8]);
            page.request.path.clone_from(&page.destination_path);
        }
        let (dest, rel) = (&page.destination_path, &page.source_path);
        if let Some(other) = destinations.insert(dest.clone(), rel.clone()) {
            bail!("duplicate destination path collision: {other} and {rel} both map to {dest}");
        }
    }
    Ok(())
}

fn normalize_tier(tier: Option<&str>) -> Result<String> {
    let tier = tier.unwrap_or("semantic").trim();
    match tier {
        "working" | "episodic" | "semantic" | "procedural" => Ok(tier.to_owned()),
        other => bail!("unsupported tier '{other}'"),
    }
}

#[derive(Default)]
struct ParsedMarkdown {
    body: String,
    title: Option<String>,
    kind: Option<String>,
    tier: Option<String>,
    tags: Vec<String>,
    pinned: bool,
}

/// Split an OMC page into frontmatter fields and body.
fn parse_markdown(input: &str) -> Result<ParsedMarkdown> {
    let mut out = ParsedMarkdown::default();
    let (frontmatter, body) = split_frontmatter(input)?;
    if let Some(map) = frontmatter.as_ref() {
        out.title = yaml_string(map, "title");
        out.kind = yaml_string(map, "kind");
        out.tier = yaml_string(map, "tier");
        out.pinned = yaml_bool(map, "pinned").unwrap_or(false);
        out.tags = yaml_tags(map);
    }
    if out.title.is_none() {
        out.title = first_h1(&body);
    }
    out.body = body;
    Ok(out)
}

/// Split a Markdown page into its YAML frontmatter mapping (when the block
/// is a mapping) and its body. Each fence accepts LF or CRLF independently
/// because a file can have mixed line endings. The body keeps its original
/// bytes, and a leading UTF-8 BOM marks the encoding rather than content.
fn split_frontmatter(input: &str) -> Result<(Option<YamlMap>, String)> {
    let input = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let Some(rest) = input
        .strip_prefix("---\r\n")
        .or_else(|| input.strip_prefix("---\n"))
    else {
        return Ok((None, input.to_owned()));
    };
    // The closing fence may also end the file with no line ending after it.
    let mut offset = 0;
    let split = rest.split_inclusive('\n').find_map(|line| {
        let line_start = offset;
        offset += line.len();
        matches!(line, "---\r\n" | "---\n" | "---").then(|| (&rest[..line_start], &rest[offset..]))
    });
    let Some((yaml, body)) = split else {
        return Ok((None, input.to_owned()));
    };
    let yaml = yaml
        .strip_suffix('\n')
        .unwrap_or(yaml)
        .trim_end_matches('\r');
    let value: serde_json::Value =
        serde_saphyr::from_str_with_options(yaml, frontmatter_parse_options())
            .context("parse YAML frontmatter")?;
    let map = match value {
        serde_json::Value::Object(map) => Some(map),
        _ => None,
    };
    Ok((map, body.to_owned()))
}

/// Read frontmatter the way `serde_yaml` 0.9 did, matching the server's
/// parser: YAML 1.2 booleans (`pinned: yes` stays a string, so not pinned),
/// `<<` as an ordinary key, and `.inf`/`.nan` kept as text instead of
/// failing the page.
fn frontmatter_parse_options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        strict_booleans: true,
        merge_keys: serde_saphyr::MergeKeyPolicy::AsOrdinary,
        ignore_binary_tag_for_string: true,
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::AsString,
        with_snippet: false,
        budget: serde_saphyr::budget! { max_depth: 128 },
    }
}

type YamlMap = serde_json::Map<String, serde_json::Value>;

fn yaml_string(map: &YamlMap, key: &str) -> Option<String> {
    map.get(key)
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .filter(|s| !s.trim().is_empty())
}
fn yaml_bool(map: &YamlMap, key: &str) -> Option<bool> {
    map.get(key).and_then(|v| v.as_bool())
}
fn yaml_tags(map: &YamlMap) -> Vec<String> {
    match map.get("tags") {
        Some(serde_json::Value::Array(seq)) => seq
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        Some(v) => v.as_str().map(|s| vec![s.to_owned()]).unwrap_or_default(),
        None => Vec::new(),
    }
}
fn first_h1(body: &str) -> Option<String> {
    first_h1_line(body).map(str::to_owned)
}

/// The text of the first H1 line outside code and raw HTML blocks, read the
/// way the server's `derive_title` reads it (#3471). A `# ` line inside a
/// fence, even one opened by a list marker (`- ```sh`), is a shell or Python
/// comment, and a line inside an HTML comment or `<pre>` block is not a heading.
fn first_h1_line(body: &str) -> Option<&str> {
    use pulldown_cmark::{Event, Options, Parser, Tag};

    // The block structure the server's `markdown_options()` parses.
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_SMART_PUNCTUATION;
    let mut blocks = Parser::new_ext(body, options)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock) => Some(range),
            _ => None,
        })
        .peekable();
    let mut offset = 0;
    body.split_inclusive('\n').find_map(|line| {
        let start = offset;
        offset += line.len();
        while blocks.next_if(|block| block.end <= start).is_some() {}
        if blocks.peek().is_some_and(|block| block.start < offset) {
            return None;
        }
        atx_h1_title(line.trim_end_matches(['\r', '\n']))
    })
}

/// Extract the text of a CommonMark §4.2 ATX H1 heading line.
///
/// Accepts 0–3 leading ASCII spaces, a single `#` followed by a space or tab,
/// and strips an optional closing `#` sequence preceded by a space or tab.
/// Mirrors the server's `ai_memory_wiki::atx_h1_title`, so an imported page
/// gets the title the server would derive.
fn atx_h1_title(line: &str) -> Option<&str> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let after_hash = line[leading_spaces..].strip_prefix('#')?;
    let after_delim = after_hash
        .strip_prefix(' ')
        .or_else(|| after_hash.strip_prefix('\t'))?;
    let content = after_delim.trim();
    let without_closing = content.trim_end_matches('#');
    let title = if without_closing.len() == content.len() {
        content
    } else if without_closing.is_empty() {
        return None;
    } else if without_closing.ends_with([' ', '\t']) {
        without_closing.trim_end()
    } else {
        content
    };
    (!title.is_empty()).then_some(title)
}

fn validate_source_rel(rel: &str) -> Result<()> {
    let p = Path::new(rel);
    if p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        bail!("unsafe source relative path: {rel}");
    }
    Ok(())
}

fn validate_destination_path(path: &str) -> Result<()> {
    let p = Path::new(path);
    if p.is_absolute()
        || path.starts_with('/')
        || path.contains('\\')
        || p.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!("unsafe destination path: {path}");
    }
    let first = path.split('/').next().unwrap_or_default();
    if matches!(
        first,
        "_rules"
            | "_internal"
            | ".git"
            | "sessions"
            | "session-logs"
            | "procedures"
            | "decisions"
            | "gotchas"
    ) {
        bail!("reserved destination prefix: {first}");
    }
    if !path.ends_with(".md") {
        bail!("destination path must end in .md");
    }
    if let Some(component) = path.split('/').find(|component| {
        let stem = component.split('.').next().unwrap_or(component);
        DOS_DEVICE_NAMES.contains(&stem.trim_end_matches(' ').to_ascii_lowercase().as_str())
    }) {
        bail!(
            "destination path {path} uses the reserved device name {component:?}, which the \
             server refuses; rename the source file"
        );
    }
    Ok(())
}

/// Names Windows resolves to a device whatever the extension, mirrored from
/// `is_dos_device_name` in `ai-memory-core/src/ids.rs` (a test keeps the two
/// lists equal). The server refuses a page path with one in any component, so
/// planning refuses it too instead of failing partway through a live import.
const DOS_DEVICE_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "com¹", "com²", "com³", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8",
    "lpt9", "conin$", "conout$", "lpt¹", "lpt²", "lpt³",
];

fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in s.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "page".into()
    } else {
        trimmed
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

struct ImportClient {
    client: reqwest::Client,
    origin: String,
    base_path: String,
    token: Option<String>,
    mcp_session: Mutex<Option<Option<String>>>,
    mcp_request_id: AtomicU64,
}

/// A `404` from `/api/v1` means "absent" only when the API answered it with
/// its JSON `{"error": …}` body. A server started without `--enable-api` (or
/// `--enable-web`) answers every `/api/v1` path with a bare `404`; reading
/// that as "no page here" let an OMC import overwrite existing pages without
/// `--overwrite`.
async fn api_reports_absent(resp: reqwest::Response) -> Result<()> {
    let body: serde_json::Value =
        mcp::read_capped_json(resp, "/api/v1 not-found", mcp::MAX_RESPONSE_BYTES)
            .await
            .unwrap_or(serde_json::Value::Null);
    if body.get("error").is_some_and(serde_json::Value::is_string) {
        Ok(())
    } else {
        bail!(
            "the server answered /api/v1 with a bare HTTP 404, so the importer cannot check \
             existing pages; start `ai-memory serve` with --enable-api (or --enable-web)"
        )
    }
}

impl ImportClient {
    /// Env-only construction shortcut for tests. Production paths call
    /// `connect` so `--auth-token-file` / `--data-dir` are honored.
    #[cfg(test)]
    fn new(server_url: &str) -> Result<Self> {
        Self::connect(server_url, None, None)
    }

    /// Construct the client, resolving the bearer from the environment, an
    /// explicit `--auth-token-file`, or the CLI's stored `<data_dir>/auth-tokens/default` (#2671).
    fn connect(
        server_url: &str,
        auth_token_file: Option<&Path>,
        data_dir: Option<&Path>,
    ) -> Result<Self> {
        let token = resolve_auth_token(
            std::env::var("AI_MEMORY_AUTH_TOKEN").ok(),
            auth_token_file,
            data_dir,
        )?;
        let (client, warning) = Self::build_with_token(server_url, token)?;
        if let Some(warning) = warning {
            eprintln!("{warning}");
        }
        Ok(client)
    }

    fn build_with_token(server_url: &str, token: Option<String>) -> Result<(Self, Option<String>)> {
        let url = Url::parse(server_url).context("invalid --server-url")?;
        if !matches!(url.scheme(), "http" | "https") {
            bail!("--server-url must be http or https, got {:?}", url.scheme());
        }
        if !url.username().is_empty() || url.password().is_some() {
            bail!(
                "--server-url must not embed credentials; pass the token in AI_MEMORY_AUTH_TOKEN instead"
            );
        }
        if url.query().is_some() || url.fragment().is_some() {
            bail!("--server-url must not carry a query or fragment");
        }
        let origin = format!(
            "{}://{}",
            url.scheme(),
            url.host_str()
                .ok_or_else(|| anyhow!("server URL needs host"))?
        );
        let origin = if let Some(port) = url.port() {
            format!("{origin}:{port}")
        } else {
            origin
        };
        let base_path = url.path().trim_end_matches('/').to_owned();
        let base_path = if base_path == "/" {
            String::new()
        } else {
            base_path
        };
        let token = token.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        let sanitized_url = format!("{origin}{base_path}");
        let warning = (token.is_some() && cleartext_bearer_risk(&sanitized_url)).then(|| {
            format!(
                "ai-memory-importer: warning: sending the bearer token over plain http to {sanitized_url}; use https or a loopback address"
            )
        });
        Ok((
            Self {
                // Never follow a redirect: a proxy or SSO portal answering 3xx
                // would get the bearer request replayed at another origin, or
                // hand back a login page as a result (the server's thin-client
                // policy, #1932). `send` reports the 3xx instead.
                client: reqwest::Client::builder()
                    .timeout(Duration::from_secs(30))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()?,
                origin,
                base_path,
                token,
                mcp_session: Mutex::new(None),
                mcp_request_id: AtomicU64::new(0),
            },
            warning,
        ))
    }
    fn url(&self, path: &str) -> String {
        format!("{}{}{}", self.origin, self.base_path, path)
    }
    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let req = self.client.request(method, self.url(path));
        if let Some(token) = &self.token {
            req.bearer_auth(token)
        } else {
            req
        }
    }
    /// Send a request, refusing a redirect answer with a message that names
    /// it, so no caller mistakes a 3xx for its own status handling.
    async fn send(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let resp = request.send().await?;
        let status = resp.status();
        if status.is_redirection() {
            bail!(
                "{} answered HTTP {status}, a redirect the importer does not follow; point \
                 --server-url at the ai-memory server itself, not a proxy or login portal",
                self.origin
            );
        }
        Ok(resp)
    }
    async fn preflight_project(
        &self,
        workspace: &str,
        project: &str,
        create: bool,
    ) -> Result<bool> {
        let resp = self
            .send(self.request(
                reqwest::Method::GET,
                &format!(
                    "/api/v1/workspaces/{}/projects/{}/pages",
                    enc(workspace),
                    enc(project)
                ),
            ))
            .await?;
        if resp.status().is_success() {
            Ok(true)
        } else if resp.status() == StatusCode::NOT_FOUND {
            api_reports_absent(resp).await?;
            if create {
                Ok(false)
            } else {
                bail!(
                    "destination workspace/project must already exist (or pass --create-destination): HTTP 404"
                )
            }
        } else {
            bail!(
                "destination workspace/project must already exist (or pass --create-destination): HTTP {}",
                resp.status()
            )
        }
    }
    async fn existing_paths(&self, workspace: &str, project: &str) -> Result<HashMap<String, ()>> {
        let resp = self
            .send(self.request(
                reqwest::Method::GET,
                &format!(
                    "/api/v1/workspaces/{}/projects/{}/pages",
                    enc(workspace),
                    enc(project)
                ),
            ))
            .await?;
        if !resp.status().is_success() {
            bail!("list destination pages failed: HTTP {}", resp.status());
        }
        let pages: PageListBody =
            mcp::read_capped_json(resp, "page listing", mcp::MAX_LISTING_RESPONSE_BYTES).await?;
        Ok(pages
            .into_pages()
            .into_iter()
            .map(|page| (page.path, ()))
            .collect())
    }
    async fn page_exists(&self, workspace: &str, project: &str, path: &str) -> Result<bool> {
        let resp = self
            .send(self.request(
                reqwest::Method::GET,
                &format!(
                    "/api/v1/workspaces/{}/projects/{}/pages/{}",
                    enc(workspace),
                    enc(project),
                    enc_path(path)
                ),
            ))
            .await?;
        match resp.status() {
            StatusCode::OK => Ok(true),
            StatusCode::NOT_FOUND => {
                api_reports_absent(resp).await?;
                Ok(false)
            }
            s => bail!("page pre-write check failed: HTTP {s}"),
        }
    }
    async fn write_page(&self, req: &WritePageRequest) -> Result<WritePageResponse> {
        let resp = self
            .send(
                self.request(reqwest::Method::POST, "/admin/write-page")
                    .json(req),
            )
            .await?;
        if !resp.status().is_success() {
            bail!("write-page failed: HTTP {}", resp.status());
        }
        mcp::read_capped_json(resp, "write-page", mcp::MAX_RESPONSE_BYTES).await
    }

    async fn post_hook_batch(&self, events: &[PlannedHookEvent]) -> Result<HookBatchDelivery> {
        for event in events {
            ai_memory_client::check_body(&event.body)?;
            ai_memory_client::reject_sensitive(&serde_json::json!(event.url))?;
        }
        let items: Vec<_> = events
            .iter()
            .map(|event| HookBatchItem {
                url: event.url.clone(),
                body: event.body.clone(),
            })
            .collect();
        let resp = self
            .send(
                self.request(reqwest::Method::POST, "/hook/batch")
                    .json(&items),
            )
            .await?;
        let status = resp.status();
        let ack = mcp::read_capped_json(resp, "hook batch", mcp::MAX_RESPONSE_BYTES)
            .await
            .with_context(|| format!("hook batch returned HTTP {status} with an invalid ack"))?;
        Ok(HookBatchDelivery { status, ack })
    }
}

fn enc(s: &str) -> String {
    // Form encoding writes a space as `+`, which a URL path keeps literally;
    // a literal `+` is already `%2B`, so every `+` left is a space.
    url::form_urlencoded::byte_serialize(s.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}
fn enc_path(s: &str) -> String {
    s.split('/').map(enc).collect::<Vec<_>>().join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Path segments are percent-encoded: a space is `%20`. Form encoding's
    /// `+` reaches the server as a literal `+`, so a project named "My App"
    /// was looked up as "My+App".
    #[test]
    fn path_segments_encode_a_space_as_percent_20() {
        assert_eq!(enc("My App"), "My%20App");
        assert_eq!(enc("a+b"), "a%2Bb");
        assert_eq!(enc_path("omc/my notes.md"), "omc/my%20notes.md");
    }

    #[tokio::test]
    async fn rest_import_client_refuses_oversized_response_bodies() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for len in [
                mcp::MAX_LISTING_RESPONSE_BYTES + 1,
                mcp::MAX_RESPONSE_BYTES + 1,
                mcp::MAX_RESPONSE_BYTES + 1,
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut scratch = [0_u8; 4096];
                let _ = stream.read(&mut scratch).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {len}\r\nconnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let (client, _) = ImportClient::build_with_token(&format!("http://{addr}"), None).unwrap();

        let err = client.existing_paths("w", "p").await.unwrap_err();
        assert!(
            format!("{err:#}").contains("page listing response exceeds"),
            "{err:#}"
        );

        let err = client
            .write_page(&WritePageRequest {
                workspace: "w".into(),
                project: "p".into(),
                path: "notes/a.md".into(),
                body: "ok".into(),
                title: None,
                kind: None,
                tier: "semantic".into(),
                tags: Vec::new(),
                pinned: false,
            })
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("write-page response exceeds"),
            "{err:#}"
        );

        let err = client
            .post_hook_batch(&[])
            .await
            .err()
            .expect("oversized hook batch ack must fail");
        assert!(
            format!("{err:#}").contains("hook batch response exceeds"),
            "{err:#}"
        );

        server.await.unwrap();
    }
    use crate::test_http::{read_http_request, respond_json};
    use std::net::TcpListener;
    use std::thread;
    use tempfile::tempdir;

    fn write(dir: &Path, name: &str, body: &str) {
        fs::write(dir.join(name), body).unwrap();
    }

    fn write_conversation(dir: &Path, body: serde_json::Value) -> PathBuf {
        let path = dir.join("conversation.json");
        fs::write(&path, serde_json::to_vec_pretty(&body).unwrap()).unwrap();
        path
    }

    fn sample_conversation() -> serde_json::Value {
        serde_json::json!({
            "project": "memory-lab",
            "source": "chatgpt",
            "session_id": "source-conversation-42",
            "messages": [
                {"role": "system", "content": "Answer concisely."},
                {"role": "user", "content": "Why is the queue bounded?"},
                {"role": "assistant", "content": "To make backpressure explicit."}
            ]
        })
    }

    #[tokio::test]
    async fn conversation_manifest_cannot_replace_its_input() {
        let temp = tempdir().unwrap();
        let file = write_conversation(temp.path(), sample_conversation());
        let original = fs::read(&file).unwrap();
        let error = run_conversation(ConversationArgs {
            file: file.clone(),
            workspace: Some("w".into()),
            server_url: DEFAULT_SERVER_URL.into(),
            auth: Default::default(),
            apply: false,
            manifest_out: Some(file.clone()),
            create_destination: false,
            show_body: false,
            no_handoff: false,
            no_consolidate: false,
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("--manifest-out"), "{error:#}");
        assert_eq!(fs::read(&file).unwrap(), original);
    }

    #[tokio::test]
    async fn omc_manifest_cannot_replace_a_wiki_page() {
        let temp = tempdir().unwrap();
        let wiki = temp.path().join("wiki");
        fs::create_dir(&wiki).unwrap();
        let original = "# Decision\n\nKeep this Markdown.\n";
        let page = wiki.join("decision.md");
        fs::write(&page, original).unwrap();
        let args = |manifest: PathBuf, apply| OmcArgs {
            dir: wiki.clone(),
            workspace: Some("w".into()),
            project: Some("p".into()),
            server_url: "http://127.0.0.1:0".into(),
            auth: Default::default(),
            apply,
            overwrite: false,
            create_destination: false,
            pinned: false,
            include_session_logs: false,
            show_body: false,
            manifest_out: Some(manifest),
        };

        for apply in [false, true] {
            let error = run_omc(args(page.clone(), apply)).await.unwrap_err();
            assert!(error.to_string().contains("--manifest-out"), "{error:#}");
            assert_eq!(fs::read_to_string(&page).unwrap(), original);
        }
        #[cfg(unix)]
        {
            let alias = temp.path().join("alias");
            std::os::unix::fs::symlink(&wiki, &alias).unwrap();
            let error = run_omc(args(alias.join("decision.md"), false))
                .await
                .unwrap_err();
            assert!(error.to_string().contains("--manifest-out"), "{error:#}");
            assert_eq!(fs::read_to_string(&page).unwrap(), original);
        }

        let manifest = temp.path().join("manifest.json");
        run_omc(args(manifest.clone(), false)).await.unwrap();
        assert_eq!(fs::read_to_string(&page).unwrap(), original);
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
        assert_eq!(manifest["entries"][0]["source_path"], "decision.md");
    }

    #[test]
    fn atomic_manifest_write_replaces_existing_file() {
        let temp = tempdir().unwrap();
        let path = temp.path().join("manifest.json");
        atomic_write(&path, b"first").unwrap();
        atomic_write(&path, b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn atomic_manifest_write_does_not_follow_legacy_predictable_temp_symlink() {
        let temp = tempdir().unwrap();
        let path = temp.path().join("manifest.json");
        let victim = temp.path().join("victim");
        fs::write(&victim, "unchanged").unwrap();
        std::os::unix::fs::symlink(&victim, temp.path().join(".manifest.json.tmp")).unwrap();

        atomic_write(&path, b"manifest").unwrap();

        assert_eq!(fs::read_to_string(victim).unwrap(), "unchanged");
        assert_eq!(fs::read(path).unwrap(), b"manifest");
    }

    #[test]
    fn parses_omc_frontmatter() {
        let parsed = parse_markdown("---\ntitle: T\nkind: rule\ntier: procedural\ntags: [a, b]\npinned: true\nextra: ignored\n---\n# Body\ntext").unwrap();
        assert_eq!(parsed.title.as_deref(), Some("T"));
        assert_eq!(parsed.kind.as_deref(), Some("rule"));
        assert_eq!(parsed.tier.as_deref(), Some("procedural"));
        assert_eq!(parsed.tags, vec!["a", "b"]);
        assert!(parsed.pinned);
        assert_eq!(parsed.body, "# Body\ntext");
    }

    /// `serde_yaml` 0.9 read YAML 1.1 words as text, so `pinned: yes` never
    /// pinned a page and a bare `tags:` word stayed a one-item list.
    #[test]
    fn omc_frontmatter_keeps_yaml_1_1_words_as_text() {
        let parsed = parse_markdown("---\ntitle: yes\npinned: yes\ntags: on\n---\nbody").unwrap();
        assert_eq!(parsed.title.as_deref(), Some("yes"));
        assert!(!parsed.pinned);
        assert_eq!(parsed.tags, vec!["on"]);

        assert!(parse_markdown("---\ntitle: a\ntitle: b\n---\nbody").is_err());
    }

    /// `.inf`/`.nan` stay text instead of failing the page or turning into
    /// `null`, and `<<` is an ordinary key, across serde-saphyr upgrades.
    #[test]
    fn omc_frontmatter_keeps_non_finite_floats_and_merge_keys_as_written() {
        let (map, _) =
            split_frontmatter("---\ntitle: .inf\nscore: -.inf\nratio: .nan\n<<: x\n---\nbody")
                .unwrap();
        let map = map.unwrap();
        assert_eq!(yaml_string(&map, "title").as_deref(), Some(".inf"));
        assert_eq!(map["score"], serde_json::json!("-.inf"));
        assert_eq!(map["ratio"], serde_json::json!(".nan"));
        assert_eq!(map["<<"], serde_json::json!("x"));
        assert_eq!(
            parse_markdown("---\ntitle: .inf\n---\nbody")
                .unwrap()
                .title
                .as_deref(),
            Some(".inf")
        );
    }

    /// A `# ` line inside fenced code is a shell or Python comment, not the
    /// page's H1; the server's `derive_title` skips fences the same way.
    #[test]
    fn title_skips_comment_lines_inside_code_fences() {
        let parsed = parse_markdown("```bash\n# install deps\nnpm i\n```\n# Real Title\n").unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Real Title"));
        let tilde = parse_markdown("~~~~\n# not it\n~~~\n# still code\n~~~~\n# Title\n").unwrap();
        assert_eq!(tilde.title.as_deref(), Some("Title"));
        let none = parse_markdown("```sh\n# just a comment\n```\nbody\n").unwrap();
        assert_eq!(none.title, None);
        let inline = parse_markdown("```code``` text\n# After\n").unwrap();
        assert_eq!(inline.title.as_deref(), Some("After"));
    }

    /// Code inside a list item and raw HTML blocks are not headings (#3471).
    #[test]
    fn title_skips_examples_in_list_fences_and_raw_html_blocks() {
        for example in [
            "- ```sh\n  # install deps\n  npm ci\n  ```",
            "1. ~~~sh\r\n   # install deps\r\n   ~~~",
            "<pre>\n# install deps\n</pre>",
        ] {
            assert_eq!(first_h1_line(example), None, "{example:?}");
            let body = format!("{example}\n\n# Using `npm`\n");
            assert_eq!(first_h1_line(&body), Some("Using `npm`"), "{example:?}");
        }
    }

    #[test]
    fn title_skips_html_comment_blocks_outside_code_fences() {
        for (body, expected) in [
            (
                "   <!--\r\n# Template\r\n-->\r\n# Public\r\n",
                Some("Public"),
            ),
            ("<!--\n# Hidden only\n", None),
            ("<!-- one line -->\n# Public\n", Some("Public")),
            ("<!--\n~~~\n-->\n# Public\n", Some("Public")),
            ("~~~html\n<!--\n~~~\n# Public\n", Some("Public")),
            ("Inline <!--\n# Public\n", Some("Public")),
            ("    <!--\n# Public\n", Some("Public")),
        ] {
            assert_eq!(first_h1_line(body), expected, "{body:?}");
        }
    }

    /// The same H1 forms the server's `derive_title` accepts (#3073).
    #[test]
    fn title_follows_commonmark_atx_h1_rules() {
        for (body, expected) in [
            ("   # Indented H1\n", Some("Indented H1")),
            ("#\tTab After Hash\n", Some("Tab After Hash")),
            ("# Title with Closing ###   \n", Some("Title with Closing")),
            ("# C#\n", Some("C#")),
            ("# ###\n# Real Title\n", Some("Real Title")),
            ("    # Indented code\n", None),
            ("#hashtag\n", None),
        ] {
            assert_eq!(
                parse_markdown(body).unwrap().title.as_deref(),
                expected,
                "{body:?}"
            );
        }
    }

    /// A frontmatter-only page whose closing fence ends the file with no
    /// final newline, which the server's parser has accepted since #1402.
    #[test]
    fn parses_omc_frontmatter_closed_at_end_of_file() {
        let parsed = parse_markdown("---\ntitle: T\ntier: procedural\npinned: true\n---").unwrap();
        assert_eq!(parsed.title.as_deref(), Some("T"));
        assert_eq!(parsed.tier.as_deref(), Some("procedural"));
        assert!(parsed.pinned);
        assert_eq!(parsed.body, "");

        let crlf = parse_markdown("\u{feff}---\r\ntitle: T\r\n---").unwrap();
        assert_eq!(crlf.title.as_deref(), Some("T"));
        assert_eq!(crlf.body, "");

        let not_a_fence = parse_markdown("---\ntitle: T\n----").unwrap();
        assert_eq!(not_a_fence.title, None);

        let empty = parse_markdown("---\n---").unwrap();
        assert_eq!(empty.body, "");
        let empty_with_body = parse_markdown("---\n---\n# Body\n").unwrap();
        assert_eq!(empty_with_body.title.as_deref(), Some("Body"));
        assert_eq!(empty_with_body.body, "# Body\n");
    }

    /// A wiki checked out on Windows with `core.autocrlf=true`, or saved
    /// there by an editor, has CRLF line endings; one saved as "UTF-8 with
    /// BOM" opens with U+FEFF. Either used to miss the fence, so kind, tier,
    /// tags and pin were dropped and the YAML block was imported as body.
    #[test]
    fn parses_omc_frontmatter_with_crlf_or_a_bom() {
        let crlf = "---\r\ntitle: T\r\nkind: rule\r\ntier: procedural\r\ntags: [a, b]\r\npinned: true\r\n---\r\n# Body\r\ntext";
        let parsed = parse_markdown(crlf).unwrap();
        assert_eq!(parsed.title.as_deref(), Some("T"));
        assert_eq!(parsed.kind.as_deref(), Some("rule"));
        assert_eq!(parsed.tier.as_deref(), Some("procedural"));
        assert_eq!(parsed.tags, vec!["a", "b"]);
        assert!(parsed.pinned);
        assert_eq!(
            parsed.body, "# Body\r\ntext",
            "the body keeps its line endings"
        );

        let bom = parse_markdown("\u{feff}---\ntier: procedural\n---\n# Body\ntext").unwrap();
        assert_eq!(bom.tier.as_deref(), Some("procedural"));
        assert_eq!(bom.title.as_deref(), Some("Body"));
        assert_eq!(bom.body, "# Body\ntext");
    }

    #[test]
    fn parses_omc_frontmatter_with_mixed_line_endings() {
        let body = "# Body\r\ntext\n---\r\nmore text\n";
        for (open, close) in [("---\r\n", "---\n"), ("---\n", "---\r\n")] {
            let input = format!(
                "{open}title: Metadata title\r\nkind: rule\ntier: procedural\r\n\
                 tags: [ops]\npinned: true\r\nnotes: |-\n  ---\r\n{close}{body}"
            );
            let parsed = parse_markdown(&input).unwrap();
            assert_eq!(parsed.title.as_deref(), Some("Metadata title"));
            assert_eq!(parsed.kind.as_deref(), Some("rule"));
            assert_eq!(parsed.tier.as_deref(), Some("procedural"));
            assert_eq!(parsed.tags, vec!["ops"]);
            assert!(parsed.pinned);
            assert_eq!(parsed.body, body);
        }

        let empty = parse_markdown("---\r\n---\n# Body\r\n").unwrap();
        assert_eq!(empty.body, "# Body\r\n");
    }

    #[test]
    fn planning_rejects_unknown_tier_before_live_write() {
        let td = tempdir().unwrap();
        write(td.path(), "note.md", "---\ntier: legendary\n---\n# Note");
        assert!(
            plan_omc_wiki(td.path(), "w", "p", false, false, None)
                .unwrap_err()
                .to_string()
                .contains("unsupported tier")
        );
    }

    #[test]
    fn omc_wiki_page_over_the_cap_is_refused_by_size() {
        let td = tempdir().unwrap();
        // One byte over the page cap: the read must refuse by size rather
        // than buffering the whole file into memory.
        let oversized = "x".repeat((MAX_OMC_PAGE_BYTES + 1) as usize);
        write(td.path(), "huge.md", &oversized);
        let error = plan_omc_wiki(td.path(), "w", "p", false, false, None)
            .expect_err("an oversized OMC page must be refused");
        let shown = error.to_string();
        assert!(
            shown.contains("exceeds") && shown.contains("huge.md"),
            "expected a size refusal naming the file, got: {shown}"
        );
    }

    #[test]
    fn skips_index_and_session_logs_by_default() {
        let td = tempdir().unwrap();
        write(td.path(), "index.md", "# Index");
        write(td.path(), "session-log-1.md", "# Log");
        write(td.path(), "note.md", "# Note");
        let pages = plan_omc_wiki(td.path(), "w", "p", false, false, None).unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].destination_path, "omc/note.md");
    }

    /// A credential in a note's file name stays out of the wiki path, as it
    /// does for document import (#3269); an ordinary name keeps its slug.
    #[test]
    fn omc_destination_paths_redact_file_name_credentials() {
        let td = tempdir().unwrap();
        let token = concat!("sk-", "1234567890abcdefghijklmnop"); // split for secret scanners
        write(td.path(), &format!("notes-{token}.md"), "# Leaky");
        write(td.path(), "plain note.md", "# Plain");
        let pages = plan_omc_wiki(td.path(), "w", "p", false, false, None).unwrap();
        let mut paths: Vec<_> = pages.iter().map(|p| p.destination_path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[1], "omc/plain-note.md");
        assert!(!paths[0].contains("1234567890"), "{}", paths[0]);
    }

    #[test]
    fn path_traversal_rejected() {
        assert!(validate_source_rel("../x.md").is_err());
        assert!(validate_destination_path("omc/../x.md").is_err());
        assert!(validate_destination_path("/omc/x.md").is_err());
    }

    #[test]
    fn windows_device_names_are_refused_while_planning() {
        for path in [
            "omc/aux.md",
            "omc/CON.md",
            "omc/nul.backup.md",
            "omc/com1.md",
            "omc/lpt9.md",
            "omc/conout$.md",
            "aux/note.md",
        ] {
            let err = validate_destination_path(path).unwrap_err().to_string();
            assert!(err.contains("reserved device name"), "{path}: {err}");
        }
        for path in [
            "omc/auxiliary.md",
            "omc/console.md",
            "omc/com10.md",
            "omc/nullable.md",
        ] {
            validate_destination_path(path).unwrap();
        }
        let td = tempdir().unwrap();
        write(td.path(), "alpha.md", "# Alpha");
        write(td.path(), "aux.md", "# Aux");
        let err = plan_omc_wiki(td.path(), "w", "p", false, false, None).unwrap_err();
        assert!(err.to_string().contains("reserved device name"), "{err:#}");
    }

    /// The importer cannot depend on `ai-memory-core`, so it keeps a copy of
    /// the server's device-name list. A name added on one side only would let
    /// planning accept a path the server refuses, or refuse one it accepts.
    #[test]
    fn device_names_match_the_server_list() {
        let core = include_str!("../../../crates/ai-memory-core/src/ids.rs");
        let start = core
            .find("const DOS_DEVICE_NAMES: &[&str] = &[")
            .expect("core device-name list");
        let list = &core[start..];
        let list = &list[list.find('[').unwrap() + 1..];
        let list = &list[list.find('[').unwrap() + 1..list.find("];").unwrap()];
        let mut server: Vec<&str> = list
            .split(',')
            .map(|name| name.trim().trim_matches('"'))
            .filter(|name| !name.is_empty())
            .collect();
        let mut ours = DOS_DEVICE_NAMES.to_vec();
        server.sort_unstable();
        ours.sort_unstable();
        assert_eq!(ours, server);
    }

    #[test]
    fn detects_duplicate_slug_collisions() {
        let td = tempdir().unwrap();
        write(td.path(), "A B.md", "# A");
        write(td.path(), "a-b.md", "# B");
        assert!(
            plan_omc_wiki(td.path(), "w", "p", false, false, None)
                .unwrap_err()
                .to_string()
                .contains("collision")
        );
    }

    #[test]
    fn names_that_differ_only_in_non_ascii_letters_import_apart() {
        let plan = |names: &[&str]| {
            let td = tempdir().unwrap();
            for name in names {
                write(td.path(), name, "# T");
            }
            let pages = plan_omc_wiki(td.path(), "w", "p", false, false, None).unwrap();
            for page in &pages {
                assert_eq!(page.destination_path, page.request.path);
            }
            pages
                .into_iter()
                .map(|page| (page.source_path, page.destination_path))
                .collect::<HashMap<_, _>>()
        };
        let pages = plan(&["会議.md", "設計.md", "acme 会議.md", "acme.md"]);
        let distinct: std::collections::HashSet<_> = pages.values().collect();
        assert_eq!(distinct.len(), 4, "{pages:?}");
        assert_eq!(pages["acme.md"], "omc/acme.md");
        assert!(pages["会議.md"].starts_with("omc/page-"), "{pages:?}");
        // Alone, a name keeps the path earlier imports wrote.
        assert_eq!(plan(&["会議.md"])["会議.md"], "omc/page.md");
    }

    #[test]
    fn dry_run_planning_has_no_http_client() {
        let td = tempdir().unwrap();
        write(td.path(), "note.md", "# Note");
        let pages = plan_omc_wiki(td.path(), "w", "p", false, false, None).unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].request.workspace, "w");
    }

    /// A server without `/api/v1` mounted answers every path with a bare 404.
    /// That must stop the OMC route instead of reading as "absent", which let
    /// an import overwrite existing pages without `--overwrite`. The API's own
    /// JSON 404 still means "absent", with and without `--create-destination`.
    #[tokio::test]
    async fn a_bare_404_from_api_v1_is_not_read_as_an_absent_page() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for (status, body) in [
                ("404 Not Found", ""),
                ("404 Not Found", ""),
                ("404 Not Found", "<h1>Not Found</h1>"),
                ("404 Not Found", r#"{"error":"project 'p' not found"}"#),
                ("404 Not Found", r#"{"error":"project 'p' not found"}"#),
                ("404 Not Found", r#"{"error":"page not found"}"#),
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                read_http_request(&mut socket);
                respond_json(&mut socket, status, body);
            }
        });
        let client = ImportClient::new(&base).unwrap();
        let mounted = |err: anyhow::Error| {
            let msg = format!("{err:#}");
            assert!(msg.contains("--enable-api"), "{msg}");
        };

        mounted(client.preflight_project("w", "p", true).await.unwrap_err());
        mounted(client.preflight_project("w", "p", false).await.unwrap_err());
        mounted(client.page_exists("w", "p", "omc/n.md").await.unwrap_err());

        assert!(!client.preflight_project("w", "p", true).await.unwrap());
        let missing = client.preflight_project("w", "p", false).await.unwrap_err();
        assert!(
            format!("{missing:#}").contains("must already exist"),
            "{missing:#}"
        );
        assert!(!client.page_exists("w", "p", "omc/n.md").await.unwrap());
    }

    /// The importer never follows a redirect (#1932). A server answering a
    /// GET with `302` and a POST with `307` must not get the request replayed
    /// at the `Location` origin, which answers a healthy-looking `200` to
    /// anything, and the error names the redirect.
    #[tokio::test]
    async fn import_client_does_not_follow_a_redirect() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_url = format!("http://{}", target.local_addr().unwrap());
        let contacted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&contacted);
        thread::spawn(move || {
            for stream in target.incoming() {
                let Ok(mut socket) = stream else { return };
                flag.store(true, Ordering::SeqCst);
                read_http_request(&mut socket);
                respond_json(
                    &mut socket,
                    "200 OK",
                    r#"{"page_id":"x","path":"omc/n.md","checkpoint":null}"#,
                );
            }
        });
        let source = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", source.local_addr().unwrap());
        thread::spawn(move || {
            for status in ["302 Found", "307 Temporary Redirect"] {
                let (mut socket, _) = source.accept().unwrap();
                let (headers, _) = read_http_request(&mut socket);
                let path = headers.split_whitespace().nth(1).unwrap().to_owned();
                write!(
                    socket,
                    "HTTP/1.1 {status}\r\nlocation: {target_url}{path}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                )
                .unwrap();
            }
        });

        let client = ImportClient::new(&base).unwrap();
        let get = client.page_exists("w", "p", "omc/n.md").await.unwrap_err();
        assert!(get.to_string().contains("redirect"), "{get:#}");
        let post = client
            .write_page(&WritePageRequest {
                workspace: "w".into(),
                project: "p".into(),
                path: "omc/n.md".into(),
                body: "# N".into(),
                title: None,
                kind: None,
                tier: "semantic".into(),
                tags: Vec::new(),
                pinned: false,
            })
            .await
            .unwrap_err();
        assert!(post.to_string().contains("redirect"), "{post:#}");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !contacted.load(Ordering::SeqCst),
            "the redirect target must never be contacted"
        );
    }

    #[test]
    fn write_request_json_shape() {
        let req = WritePageRequest {
            workspace: "w".into(),
            project: "p".into(),
            path: "omc/n.md".into(),
            body: "# N".into(),
            title: Some("N".into()),
            kind: Some("fact".into()),
            tier: "semantic".into(),
            tags: vec!["omc".into()],
            pinned: true,
        };
        let v = serde_json::to_value(req).unwrap();
        assert_eq!(v["workspace"], "w");
        assert_eq!(v["project"], "p");
        assert_eq!(v["path"], "omc/n.md");
        assert_eq!(v["body"], "# N");
        assert_eq!(v["pinned"], true);
    }

    #[test]
    fn parses_current_bare_api_page_list_shape() {
        let body = r#"[{"path":"omc/a.md"},{"path":"notes/b.md"}]"#;
        let parsed: PageListBody = serde_json::from_str(body).unwrap();
        let paths: Vec<_> = parsed.into_pages().into_iter().map(|p| p.path).collect();
        assert_eq!(paths, vec!["omc/a.md", "notes/b.md"]);
    }

    #[test]
    fn parses_legacy_wrapped_api_page_list_shape() {
        let body = r#"{"pages":[{"path":"omc/a.md"},{"path":"notes/b.md"}]}"#;
        let parsed: PageListBody = serde_json::from_str(body).unwrap();
        let paths: Vec<_> = parsed.into_pages().into_iter().map(|p| p.path).collect();
        assert_eq!(paths, vec!["omc/a.md", "notes/b.md"]);
    }

    #[test]
    fn auth_header_uses_bearer_scheme() {
        let rb = reqwest::Client::new()
            .get("http://127.0.0.1/")
            .bearer_auth("secret-token");
        let req = rb.build().unwrap();
        assert_eq!(
            req.headers().get(reqwest::header::AUTHORIZATION).unwrap(),
            "Bearer secret-token"
        );
        let dbg = format!("{:?}", req.headers());
        assert!(!dbg.contains("AI_MEMORY_AUTH_TOKEN"));
    }

    #[test]
    fn overwrite_requires_explicit_flag() {
        let args = OmcArgs {
            dir: PathBuf::from("."),
            workspace: Some("w".into()),
            project: Some("p".into()),
            server_url: DEFAULT_SERVER_URL.into(),
            auth: Default::default(),
            apply: true,
            manifest_out: Some(PathBuf::from("m.json")),
            create_destination: false,
            overwrite: false,
            include_session_logs: false,
            show_body: false,
            pinned: false,
        };
        assert!(!args.overwrite);
    }

    #[test]
    fn external_plan_is_ordered_bounded_and_does_not_impersonate_a_live_agent() {
        let td = tempdir().unwrap();
        let file = write_conversation(td.path(), sample_conversation());
        let plan = plan_external_conversation(&file, "default", DEFAULT_SERVER_URL).unwrap();

        assert_eq!(plan.events.len(), 5);
        assert_eq!(plan.events[0].event, "session-start");
        assert_eq!(plan.events[2].event, "user-prompt");
        assert_eq!(plan.events[3].event, "external.assistant-message");
        assert_eq!(plan.events[4].event, "session-end");
        for (index, event) in plan.events.iter().enumerate() {
            assert_eq!(event.index, index);
            assert_eq!(event.ingest_key.len(), 64);
            let url = Url::parse(&event.url).unwrap();
            let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(
                query.get("agent").map(String::as_str),
                Some("external-import")
            );
            assert_ne!(query.get("agent").map(String::as_str), Some("codex"));
            assert_ne!(query.get("agent").map(String::as_str), Some("claude-code"));
            // Every external-conversation event opts its ingest key into
            // server-side retention so periodic re-imports stay idempotent
            // past the ordinary-key TTL (#2626).
            assert_eq!(
                query.get("ingest_retain").map(String::as_str),
                Some("1"),
                "{} event must request ingest-key retention",
                event.event
            );
        }
        let assistant_query: HashMap<_, _> = Url::parse(&plan.events[3].url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        assert_eq!(
            assistant_query.get("extension").map(String::as_str),
            Some(EXTERNAL_IMPORT_EXTENSION)
        );
        assert_eq!(
            assistant_query.get("source_event").map(String::as_str),
            Some("assistant-message")
        );
    }

    #[test]
    fn message_author_is_kept_in_the_imported_text_for_every_role() {
        // #2681: a per-message author must survive into what the server
        // stores (title and body), not collapse to the importing identity.
        let td = tempdir().unwrap();
        let mut source = sample_conversation();
        for (message, author) in source["messages"].as_array_mut().unwrap().iter_mut().zip([
            "moderator",
            "Ana Souza",
            "research-bot",
        ]) {
            message["author"] = author.into();
        }
        let file = write_conversation(td.path(), source);
        let plan = plan_external_conversation(&file, "default", DEFAULT_SERVER_URL).unwrap();

        assert_eq!(
            plan.events[1].body["message"],
            "moderator: Answer concisely."
        );
        assert_eq!(
            plan.events[2].body["prompt"],
            "Ana Souza: Why is the queue bounded?"
        );
        assert_eq!(
            plan.events[3].body["message"],
            "research-bot: To make backpressure explicit."
        );
        assert_eq!(
            plan.events[3].body["title"],
            "research-bot: To make backpressure explicit."
        );
        for event in &plan.events {
            ai_memory_client::check_body(&event.body).unwrap();
            assert!(event.body.get("author").is_none());
            assert!(event.body.get("author_id").is_none());
        }

        let plain = write_conversation(td.path(), sample_conversation());
        let unattributed =
            plan_external_conversation(&plain, "default", DEFAULT_SERVER_URL).unwrap();
        assert_ne!(plan.transcript_sha256, unattributed.transcript_sha256);
        assert_ne!(plan.events[2].ingest_key, unattributed.events[2].ingest_key);
    }

    #[test]
    fn absent_or_null_author_keeps_existing_import_identities() {
        let td = tempdir().unwrap();
        let file = write_conversation(td.path(), sample_conversation());
        let omitted = plan_external_conversation(&file, "default", DEFAULT_SERVER_URL).unwrap();
        let mut source = sample_conversation();
        for message in source["messages"].as_array_mut().unwrap() {
            message["author"] = serde_json::Value::Null;
        }
        let file = write_conversation(td.path(), source);
        let null = plan_external_conversation(&file, "default", DEFAULT_SERVER_URL).unwrap();

        assert_eq!(
            omitted.events[2].body["prompt"],
            "Why is the queue bounded?"
        );
        // Identities an importer without author support produced for this
        // envelope. A timer re-import after upgrading must reuse them, or the
        // server would store the whole transcript a second time.
        assert_eq!(
            omitted.transcript_sha256,
            "d1c1b99e01a8b95c4c63bffc9b474f200951a79f828be223a1c4c61b95980459"
        );
        let keys: Vec<_> = omitted
            .events
            .iter()
            .map(|e| e.ingest_key.as_str())
            .collect();
        assert_eq!(
            keys,
            [
                "7788e334f61026b03320571eab63422f774da19aaeefd03430b887900fbe1a5b",
                "7585c7bd6fed70d481b186af4ffe5e022a389dcc0629a924e666fd91aa677a35",
                "fe3937c16fad50eab4df3437d3fe1d755a2d43df64da545208c3bd5132efaa11",
                "ccfd85b64f72159d94ff4e442d702f3adbae6d44261b40537a40adc526c2d0f5",
                "fbf58839831b380771d86ada8d2557af697dc58d4f41e7f8d479d2a99a5dfa0a",
            ]
        );
        assert_eq!(omitted.transcript_sha256, null.transcript_sha256);
        for (a, b) in omitted.events.iter().zip(&null.events) {
            assert_eq!(a.ingest_key, b.ingest_key);
            assert_eq!(a.body, b.body);
        }
    }

    #[test]
    fn message_author_is_bounded_single_line_and_sanitized() {
        let td = tempdir().unwrap();
        let plan_with_author = |author: &str| {
            let mut source = sample_conversation();
            source["messages"][1]["author"] = author.into();
            let file = write_conversation(td.path(), source);
            plan_external_conversation(&file, "default", DEFAULT_SERVER_URL)
        };
        for bad in [
            "   ",
            "Ana\nSouza",
            "Ana\u{1b}[31m",
            "Ana\u{2028}Souza",
            "Ana\u{2029}Souza",
            &"a".repeat(MAX_MESSAGE_AUTHOR_BYTES + 1),
        ] {
            let error = plan_with_author(bad).unwrap_err().to_string();
            assert!(error.contains("messages[1].author"), "{bad:?}: {error}");
        }
        assert!(plan_with_author(&"a".repeat(MAX_MESSAGE_AUTHOR_BYTES)).is_ok());

        let plan = plan_with_author("  token=abcdefghijklmnop \u{202e}Ana  ").unwrap();
        let prompt = plan.events[2].body["prompt"].as_str().unwrap();
        assert!(!prompt.contains("abcdefghijklmnop"), "{prompt}");
        assert!(!prompt.contains('\u{202e}'), "{prompt}");
        assert!(
            prompt.ends_with("Ana: Why is the queue bounded?"),
            "{prompt}"
        );

        // The prefix counts toward the per-event cap, never past it.
        let mut source = sample_conversation();
        source["messages"][2]["author"] = "research-bot".into();
        source["messages"][2]["content"] = "x".repeat(MAX_EXTENSION_MESSAGE_BYTES).into();
        let file = write_conversation(td.path(), source);
        let plan = plan_external_conversation(&file, "default", DEFAULT_SERVER_URL).unwrap();
        let message = plan.events[3].body["message"].as_str().unwrap();
        assert!(message.starts_with("research-bot: "));
        assert_eq!(message.len(), MAX_EXTENSION_MESSAGE_BYTES);
        assert_eq!(plan.truncated_messages, 1);
    }

    #[test]
    fn stable_ids_make_replays_idempotent_and_new_generations_reend() {
        let td = tempdir().unwrap();
        let file = write_conversation(td.path(), sample_conversation());
        let first = plan_external_conversation(&file, "default", DEFAULT_SERVER_URL).unwrap();
        let replay = plan_external_conversation(&file, "default", DEFAULT_SERVER_URL).unwrap();
        assert_eq!(first.stable_session_id, replay.stable_session_id);
        assert_eq!(first.transcript_sha256, replay.transcript_sha256);
        assert_eq!(
            first
                .events
                .iter()
                .map(|event| &event.ingest_key)
                .collect::<Vec<_>>(),
            replay
                .events
                .iter()
                .map(|event| &event.ingest_key)
                .collect::<Vec<_>>()
        );

        let mut extended = sample_conversation();
        extended["messages"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"role": "user", "content": "What changed?"}));
        write_conversation(td.path(), extended);
        let next = plan_external_conversation(&file, "default", DEFAULT_SERVER_URL).unwrap();
        assert_eq!(first.stable_session_id, next.stable_session_id);
        assert_ne!(first.transcript_sha256, next.transcript_sha256);
        assert_eq!(first.events[0].ingest_key, next.events[0].ingest_key);
        assert_ne!(
            first.events.last().unwrap().ingest_key,
            next.events.last().unwrap().ingest_key,
            "a changed transcript needs a fresh SessionEnd generation"
        );
    }

    #[test]
    fn external_text_is_sanitized_before_any_hook_body_is_built() {
        let td = tempdir().unwrap();
        let secret = "github_pat_1234567890abcdefghijklmnop";
        let file = write_conversation(
            td.path(),
            serde_json::json!({
                "project": "p",
                "source": "chatgpt",
                "session_id": "s",
                "messages": [
                    {"role": "user", "content": format!("token={secret}\nBearer abcdefghijklmnop")}
                ]
            }),
        );
        let plan = plan_external_conversation(&file, "w", DEFAULT_SERVER_URL).unwrap();
        let serialized = serde_json::to_string(&plan.events).unwrap();
        assert!(!serialized.contains(secret));
        assert!(!serialized.contains("abcdefghijklmnop"));
        assert!(serialized.contains("REDACTED"));
    }

    #[tokio::test]
    async fn malformed_or_hostile_source_fails_before_manifest_or_http() {
        let td = tempdir().unwrap();
        let file = write_conversation(
            td.path(),
            serde_json::json!({
                "project": "p",
                "source": "chatgpt",
                "session_id": "s",
                "messages": [{"role": "tool", "content": "hostile"}],
                "unexpected": true
            }),
        );
        let manifest = td.path().join("manifest.json");
        let error = run_conversation(ConversationArgs {
            file,
            workspace: Some("w".into()),
            // If planning accidentally reaches HTTP setup, this URL is invalid.
            server_url: "not a url".into(),
            auth: Default::default(),
            apply: true,
            manifest_out: Some(manifest.clone()),
            create_destination: false,
            show_body: false,
            no_handoff: false,
            no_consolidate: false,
        })
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("parse generic conversation JSON")
        );
        assert!(
            !manifest.exists(),
            "invalid input must have zero side effects"
        );
    }

    #[tokio::test]
    async fn live_import_round_trips_preflight_and_one_ordered_hook_batch() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut preflight, _) = listener.accept().unwrap();
            let (headers, body) = read_http_request(&mut preflight);
            assert!(
                headers.starts_with("GET /api/v1/workspaces/default/projects/memory-lab/pages ")
            );
            assert!(body.is_empty());
            respond_json(&mut preflight, "200 OK", "[]");

            let (mut hook, _) = listener.accept().unwrap();
            let (headers, body) = read_http_request(&mut hook);
            assert!(headers.starts_with("POST /hook/batch "));
            let batch: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let items = batch.as_array().unwrap();
            assert_eq!(items.len(), 5);
            assert!(
                items[0]["url"]
                    .as_str()
                    .unwrap()
                    .contains("event=session-start")
            );
            assert!(
                items[2]["url"]
                    .as_str()
                    .unwrap()
                    .contains("event=user-prompt")
            );
            assert!(
                items[4]["url"]
                    .as_str()
                    .unwrap()
                    .contains("event=session-end")
            );
            assert!(items.iter().all(|item| {
                item["url"]
                    .as_str()
                    .unwrap()
                    .contains("agent=external-import")
            }));
            respond_json(&mut hook, "200 OK", r#"{"accepted":5}"#);
        });

        let td = tempdir().unwrap();
        let file = write_conversation(td.path(), sample_conversation());
        let manifest = td.path().join("manifest.json");
        run_conversation(ConversationArgs {
            file,
            workspace: Some("default".into()),
            server_url: format!("http://{address}"),
            auth: Default::default(),
            apply: true,
            manifest_out: Some(manifest.clone()),
            create_destination: false,
            show_body: false,
            no_handoff: false,
            no_consolidate: false,
        })
        .await
        .unwrap();
        server.join().unwrap();

        let persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
        assert_eq!(persisted["status"], "imported");
        assert_eq!(persisted["accepted_events"], 5);
        assert_eq!(persisted["planned_events"], 5);
    }

    #[tokio::test]
    async fn live_import_records_server_dropped_outcomes_in_the_manifest() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut preflight, _) = listener.accept().unwrap();
            let (headers, _) = read_http_request(&mut preflight);
            assert!(
                headers.starts_with("GET /api/v1/workspaces/default/projects/memory-lab/pages ")
            );
            respond_json(&mut preflight, "200 OK", "[]");

            let (mut hook, _) = listener.accept().unwrap();
            let (headers, _) = read_http_request(&mut hook);
            assert!(headers.starts_with("POST /hook/batch "));
            // Accept all five, but report that one was dropped by capture
            // policy and one was an empty session end.
            respond_json(
                &mut hook,
                "200 OK",
                r#"{"accepted":5,"results":[{"index":0,"outcome":"stored"},{"index":1,"outcome":"stored"},{"index":2,"outcome":"dropped_policy"},{"index":3,"outcome":"stored"},{"index":4,"outcome":"ignored_end"}]}"#,
            );
        });

        let td = tempdir().unwrap();
        let file = write_conversation(td.path(), sample_conversation());
        let manifest = td.path().join("manifest.json");
        run_conversation(ConversationArgs {
            file,
            workspace: Some("default".into()),
            server_url: format!("http://{address}"),
            auth: Default::default(),
            apply: true,
            manifest_out: Some(manifest.clone()),
            create_destination: false,
            show_body: false,
            no_handoff: false,
            no_consolidate: false,
        })
        .await
        .unwrap();
        server.join().unwrap();

        let persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
        assert_eq!(persisted["status"], "imported");
        // Every delivery was acknowledged, so the legacy count stays 5, but the
        // outcome breakdown now reveals the policy drop and the ignored end
        // instead of implying all five became stored observations.
        assert_eq!(persisted["accepted_events"], 5);
        assert_eq!(persisted["outcomes"]["stored"], 3);
        assert_eq!(persisted["outcomes"]["dropped_policy"], 1);
        assert_eq!(persisted["outcomes"]["ignored_end"], 1);
    }

    #[test]
    fn conversation_caps_reject_before_planning_events() {
        let td = tempdir().unwrap();
        let messages: Vec<_> = (0..=MAX_CONVERSATION_MESSAGES)
            .map(|index| serde_json::json!({"role": "user", "content": format!("m{index}")}))
            .collect();
        let file = write_conversation(
            td.path(),
            serde_json::json!({
                "project": "p",
                "source": "chatgpt",
                "session_id": "s",
                "messages": messages
            }),
        );
        let error = plan_external_conversation(&file, "w", DEFAULT_SERVER_URL).unwrap_err();
        assert!(error.to_string().contains("maximum"));
    }

    #[test]
    fn oversized_messages_are_utf8_safely_truncated_to_hook_event_caps() {
        let td = tempdir().unwrap();
        let file = write_conversation(
            td.path(),
            serde_json::json!({
                "project": "p",
                "source": "chatgpt",
                "session_id": "s",
                "messages": [
                    {"role": "user", "content": "界".repeat(MAX_USER_MESSAGE_BYTES)},
                    {"role": "assistant", "content": "界".repeat(MAX_EXTENSION_MESSAGE_BYTES)}
                ]
            }),
        );
        let plan = plan_external_conversation(&file, "w", DEFAULT_SERVER_URL).unwrap();
        assert_eq!(plan.truncated_messages, 2);
        assert!(plan.events[1].body["prompt"].as_str().unwrap().len() <= MAX_USER_MESSAGE_BYTES);
        assert!(
            plan.events[2].body["message"].as_str().unwrap().len() <= MAX_EXTENSION_MESSAGE_BYTES
        );
    }

    #[test]
    fn batch_ack_requires_every_index_and_no_failure() {
        assert!(
            HookBatchAck {
                accepted: 3,
                accepted_indices: None,
                failed_index: None,
                results: Vec::new(),
            }
            .accepted_every_event(3)
        );
        assert!(
            HookBatchAck {
                accepted: 0,
                accepted_indices: Some(vec![0, 1, 2]),
                failed_index: None,
                results: Vec::new(),
            }
            .accepted_every_event(3)
        );
        assert!(
            !HookBatchAck {
                accepted: 1,
                accepted_indices: Some(vec![0, 2]),
                failed_index: Some(1),
                results: Vec::new(),
            }
            .accepted_every_event(3)
        );
    }
    #[tokio::test]
    async fn shared_key_sanitation_precedes_plan_manifest_transport_and_exact_retry() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut raw = serde_json::json!({"session_id":"native", "cwd":"/work/app", "output":"\u{1b}[32mresult\u{1b}[0m\u{202e} token=getToken() Bearer abcdefghijklmnop", "nested":[{"accessToken":"fixture-value", "refreshToken":"fixture-value", "clientSecret":"fixture-value", "privateKey":"fixture-value", "x-api-key":"fixture-value", "OPENAI_API_KEY":"fixture-value", "cookie":"fixture-value", "credentials":"fixture-value"}], "metrics":{"max_tokens":12,"input_tokens":34,"token_count":0,"token_usage":1.25}});
        raw["metrics"] = serde_json::json!({"max_tokens":12,"input_tokens":34,"token_count":0,"token_usage":1.25,"output_tokens":9007199254740993_u64,"total_tokens":89,"totalTokens":89,"cache_read_input_tokens":2,"cache_creation_input_tokens":3,"prompt_tokens":5,"completion_tokens":7,"reasoning_tokens":11});
        raw["key_forms"] = serde_json::json!([{"auth":"fixture-value","jwt":"fixture-value","pwd":"fixture-value","bearer":"fixture-value","session_key":"fixture-value","signature":"fixture-value"}]);
        raw["plural_forms"] = serde_json::json!([{
            "api_keys":"fixture-value", "access_keys":"fixture-value", "private_keys":"fixture-value", "session_keys":"fixture-value",
            "apiKeys":["fixture-value"], "accessKeys":["fixture-value"], "privateKeys":["fixture-value"], "sessionKeys":["fixture-value"]
        }]);
        raw["controls"] = serde_json::json!({"author":"fixture-value","authority":"fixture-value","key":"fixture-value","keys":["fixture-value"]});
        raw["numeric_cases"] = serde_json::json!({"token":123456,"access_tokens":123456,"private_token_count":123456,"auth_token_usage":123456,"token_usage":{"input_tokens":12}});
        let planned = || {
            planned_hook_event(
                &base,
                "w",
                "p",
                "native",
                0,
                "post-tool-use",
                None,
                None,
                raw.clone(),
            )
            .unwrap()
        };
        let event = planned();
        assert_eq!(event.body["session_id"], raw["session_id"]);
        assert_eq!(event.body["cwd"], raw["cwd"]);
        assert_eq!(
            event.body["output"],
            sanitize_external_text(raw["output"].as_str().unwrap())
        );
        assert_eq!(event.body["metrics"], raw["metrics"]);
        assert!(
            event.body["nested"][0]
                .as_object()
                .unwrap()
                .values()
                .all(|value| value == "[REDACTED]")
        );
        assert_eq!(
            event.ingest_key,
            event_ingest_key(
                "native",
                0,
                "post-tool-use",
                &serde_json::to_vec(&event.body).unwrap()
            )
        );
        let serialized = serde_json::to_string(&event).unwrap();
        assert!(
            event.body["key_forms"][0]
                .as_object()
                .unwrap()
                .values()
                .all(|value| value == "[REDACTED]")
        );
        assert!(
            event.body["plural_forms"][0]
                .as_object()
                .unwrap()
                .values()
                .all(|value| value == "[REDACTED]")
        );
        assert!(
            event.body["numeric_cases"]
                .as_object()
                .unwrap()
                .values()
                .all(|value| value == "[REDACTED]")
        );
        assert!(event.body["controls"] == raw["controls"]);
        assert!(
            serde_json::to_vec(&event.body["metrics"]).unwrap()
                == serde_json::to_vec(&raw["metrics"]).unwrap()
        );
        assert!(!serialized.contains("abcdefghijklmnop"));
        ai_memory_client::check_body(&event.body).unwrap();
        let expected = event.body.clone();
        let server = thread::spawn(move || {
            let mut bodies = Vec::new();
            for attempt in 0..2 {
                let (mut socket, _) = listener.accept().unwrap();
                let bytes = read_http_request(&mut socket).1;
                let wire: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(wire[0]["body"], expected);
                bodies.push(bytes);
                if attempt == 1 {
                    respond_json(&mut socket, "200 OK", r#"{"accepted":1}"#);
                }
            }
            assert_eq!(bodies[0], bodies[1]);
        });
        let client = ImportClient::new(&base).unwrap();
        assert!(client.post_hook_batch(&[event]).await.is_err());
        let retry = planned();
        assert_eq!(serde_json::to_string(&retry).unwrap(), serialized);
        assert_eq!(
            client.post_hook_batch(&[retry]).await.unwrap().ack.accepted,
            1
        );
        server.join().unwrap();
    }

    #[test]
    fn sanitized_redaction_markers_survive_utf8_byte_caps_in_bodies_and_titles() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        for (role, cap) in [
            ("user", MAX_USER_MESSAGE_BYTES),
            ("assistant", MAX_EXTENSION_MESSAGE_BYTES),
        ] {
            let prefix = format!("{}{} token=", "界", "x".repeat(cap - 16));
            let source = serde_json::json!({"project":"p","source":"chatgpt","session_id":"native", "messages":[
                {"role":"user", "content":"clean control"},
                {"role":role, "content":format!("{prefix}abcdefghijklmnop\u{1b}[0m\u{202e}")},
                {"role":"assistant", "content":format!("{} token=abcdefghijklmnop", "x".repeat(145))}
            ]});
            let file = write_conversation(root, source);
            let plan = plan_external_conversation(&file, "w", DEFAULT_SERVER_URL).unwrap();
            for event in &plan.events {
                ai_memory_client::check_body(&event.body).unwrap();
                for field in ["prompt", "message", "title"] {
                    if let Some(text) = event.body[field].as_str() {
                        assert!(!text.contains("abcdefghijklmnop"));
                        assert!(!text.contains(['\u{1b}', '\u{202e}']));
                        if let Some(at) = text.rfind('[') {
                            assert!(
                                text[at..].contains(']'),
                                "redaction marker must remain whole"
                            );
                        }
                    }
                }
            }
            let body = &plan.events[2].body;
            let text = body[if role == "user" { "prompt" } else { "message" }]
                .as_str()
                .unwrap();
            assert!(text.len() <= cap);
            assert!(plan.events[3].body["title"].as_str().unwrap().len() <= 160);
            let again = plan_external_conversation(&file, "w", DEFAULT_SERVER_URL).unwrap();
            assert_eq!(plan.transcript_sha256, again.transcript_sha256);
            assert_eq!(plan.events[2].ingest_key, again.events[2].ingest_key);
        }
    }

    #[tokio::test]
    async fn sensitive_native_identity_is_refused_before_manifest_and_http_with_unicode_control() {
        let root = tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut control = sample_conversation();
        control["session_id"] = " sessão-界-opaque ".into();
        let file = write_conversation(root.path(), control.clone());
        let plan = plan_external_conversation(&file, "w", &base).unwrap();
        assert_eq!(plan.external_session_id, " sessão-界-opaque ");
        assert_eq!(
            plan.events[0].body["external_session_id"],
            control["session_id"]
        );
        assert_eq!(
            plan.stable_session_id,
            stable_external_session_id("w", "memory-lab", "chatgpt", " sessão-界-opaque ")
        );
        for (field, value) in [
            ("project", "sk-1234567890abcdefghijklmnop"),
            ("source", "sk-1234567890abcdefghijklmnop"),
            ("session_id", "sk-1234567890abcdefghijklmnop"),
            ("session_id", "\tnative"),
            ("session_id", "native\n"),
            ("session_id", "\rnative"),
        ] {
            let mut source = control.clone();
            source[field] = value.into();
            let file = write_conversation(root.path(), source);
            assert!(
                plan_external_conversation(&file, "w", &base).is_err(),
                "sensitive native identity must be refused before planning"
            );
            let manifest = root.path().join(format!("{field}-manifest.json"));
            let error = run_conversation(ConversationArgs {
                file,
                workspace: Some("w".into()),
                server_url: base.clone(),
                auth: Default::default(),
                apply: true,
                manifest_out: Some(manifest.clone()),
                create_destination: false,
                show_body: true,
                no_handoff: false,
                no_consolidate: false,
            })
            .await;
            assert!(error.is_err(), "sensitive source identity must be refused");
            assert!(!error.unwrap_err().to_string().contains("abcdefghijklmnop"));
            assert!(
                !manifest.exists(),
                "refused identity cannot create a manifest"
            );
            assert!(
                listener.accept().is_err(),
                "refused identity cannot reach HTTP"
            );
        }
        let mut oversized = control.clone();
        oversized["session_id"] = format!("native{}", " ".repeat(256)).into();
        let oversized_file = write_conversation(root.path(), oversized);
        assert!(
            plan_external_conversation(&oversized_file, "w", &base).is_err(),
            "native ID bounds apply before trimming"
        );
        let file = write_conversation(root.path(), control);
        let manifest = root.path().join("control-manifest.json");
        run_conversation(ConversationArgs {
            file,
            workspace: Some("w".into()),
            server_url: base,
            auth: Default::default(),
            apply: false,
            manifest_out: Some(manifest.clone()),
            create_destination: false,
            show_body: true,
            no_handoff: false,
            no_consolidate: false,
        })
        .await
        .unwrap();
        assert!(manifest.exists());
        assert!(listener.accept().is_err());
    }

    #[tokio::test]
    async fn preview_and_manifest_use_scrubbed_bodies_and_digest() {
        let root = tempdir().unwrap();
        let mut source = sample_conversation();
        source["messages"][1]["content"] =
            "界 token=abcdefghijklmnop[REDACTED] literal [REDACTED PRIVATE KEY]".into();
        let file = write_conversation(root.path(), source.clone());
        let plan = plan_external_conversation(&file, "w", DEFAULT_SERVER_URL).unwrap();
        let preview = serde_json::to_string(&plan.events).unwrap();
        assert!(!preview.contains("abcdefghijklmnop"));
        assert!(preview.contains("literal [REDACTED PRIVATE KEY]"));
        source["messages"][1]["content"] =
            sanitize_external_text(source["messages"][1]["content"].as_str().unwrap()).into();
        let safe_file = root.path().join("safe-conversation.json");
        fs::write(&safe_file, serde_json::to_vec(&source).unwrap()).unwrap();
        let safe = plan_external_conversation(&safe_file, "w", DEFAULT_SERVER_URL).unwrap();
        assert_eq!(plan.transcript_sha256, safe.transcript_sha256);
        assert_eq!(plan.events[2].ingest_key, safe.events[2].ingest_key);
        let manifest = root.path().join("manifest.json");
        run_conversation(ConversationArgs {
            file,
            workspace: Some("w".into()),
            server_url: DEFAULT_SERVER_URL.into(),
            auth: Default::default(),
            apply: false,
            manifest_out: Some(manifest.clone()),
            create_destination: false,
            show_body: true,
            no_handoff: false,
            no_consolidate: false,
        })
        .await
        .unwrap();
        let stored = fs::read_to_string(manifest).unwrap();
        assert!(!stored.contains("abcdefghijklmnop"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stored).unwrap()["transcript_sha256"],
            plan.transcript_sha256
        );
    }

    #[tokio::test]
    async fn forged_body_authority_is_refused_before_transport() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let clean = planned_hook_event(
            &base,
            "w",
            "p",
            "sessão-界",
            0,
            "session-start",
            None,
            None,
            serde_json::json!({"session_id":"sessão-界"}),
        )
        .unwrap();
        let mut client = ImportClient::new(&base).unwrap();
        client.client = reqwest::Client::builder()
            .timeout(Duration::from_millis(100))
            .build()
            .unwrap();
        for field in ["workspace", "project", "actor", "author_id", "headers"] {
            let mut attack = clean.clone();
            attack.body[field] = "forged".into();
            assert!(client.post_hook_batch(&[attack]).await.is_err());
            assert!(
                listener.accept().is_err(),
                "forged body authority must be refused before POST"
            );
        }
        ai_memory_client::check_body(&clean.body).unwrap();
    }
    #[test]
    fn cleartext_bearer_risk_flags_only_off_loopback_http() {
        for risky in [
            "http://memory.internal:49374",
            "http://localhost.evil.test:49374",
            "http://10.0.0.5:49374",
            "http://192.168.1.20/memory",
            "http://[2001:db8::1]:49374",
            "http://[::ffff:10.0.0.5]:49374",
        ] {
            assert!(
                cleartext_bearer_risk(risky),
                "{risky} sends the bearer in the clear"
            );
        }
        for safe in [
            "https://memory.example.com",
            "https://10.0.0.5",
            "http://127.0.0.1:49374",
            "http://localhost:49374",
            "http://sub.localhost:49374",
            "http://a.b.LOCALHOST:49374",
            "http://[::1]:49374",
            "http://[::ffff:127.0.0.1]:49374",
        ] {
            assert!(
                !cleartext_bearer_risk(safe),
                "{safe} stays encrypted or on this machine"
            );
        }
    }

    #[test]
    fn import_client_validates_url_without_echoing_secrets_and_trims_empty_tokens() {
        for bad in [
            "ftp://10.0.0.5:49374",
            "http://user:urlsecret@10.0.0.5:49374",
            "http://10.0.0.5:49374?token=urlsecret",
            "http://10.0.0.5:49374#urlsecret",
        ] {
            let err = ImportClient::build_with_token(bad, Some("tok".into()))
                .err()
                .unwrap_or_else(|| panic!("expected {bad} to fail"));
            let msg = format!("{err:#}");
            assert!(!msg.contains("urlsecret"), "secret leaked in error: {msg}");
        }

        for blank in [None, Some(String::new()), Some("  \t\n ".into())] {
            let (client, warning) =
                ImportClient::build_with_token("http://10.0.0.5:49374/base/", blank).unwrap();
            assert!(client.token.is_none());
            assert_eq!(warning, None);
            let req = client
                .request(reqwest::Method::GET, "/api/v1/health")
                .build()
                .unwrap();
            assert!(req.headers().get(reqwest::header::AUTHORIZATION).is_none());
        }

        let (client, warning) =
            ImportClient::build_with_token("http://10.0.0.5:49374/base/", Some("  tok  ".into()))
                .unwrap();
        assert_eq!(client.token.as_deref(), Some("tok"));
        let warning = warning.expect("off-loopback plain http with token must warn");
        assert!(warning.contains("http://10.0.0.5:49374/base;"), "{warning}");

        for loopback in [
            "http://sub.localhost:49374",
            "http://[::ffff:127.0.0.1]:49374",
        ] {
            let (_, warning) =
                ImportClient::build_with_token(loopback, Some("tok".into())).unwrap();
            assert_eq!(warning, None, "{loopback}");
        }
    }

    #[test]
    fn resolve_auth_token_precedence_env_then_file_then_data_dir() {
        let dir = tempdir().unwrap();
        // A populated data-dir token file (the CLI's stored credential).
        let data_dir = dir.path().join("data");
        let token_path = data_dir.join("auth-tokens").join("default");
        fs::create_dir_all(token_path.parent().unwrap()).unwrap();
        fs::write(&token_path, "data-dir-token\n").unwrap();
        // An explicit --auth-token-file.
        let file_path = dir.path().join("token.txt");
        fs::write(&file_path, "  file-token\n").unwrap();

        // 1. Env wins over everything, trimmed.
        let token = resolve_auth_token(
            Some("  env-token \n".into()),
            Some(&file_path),
            Some(&data_dir),
        )
        .unwrap();
        assert_eq!(token.as_deref(), Some("env-token"));

        // 2. An empty env falls through; the explicit file wins over data-dir.
        let token =
            resolve_auth_token(Some("   ".into()), Some(&file_path), Some(&data_dir)).unwrap();
        assert_eq!(token.as_deref(), Some("file-token"));

        // 3. No env, no file: the CLI's <data_dir>/auth-tokens/default is read.
        let token = resolve_auth_token(None, None, Some(&data_dir)).unwrap();
        assert_eq!(token.as_deref(), Some("data-dir-token"));

        // 4. Nothing configured: no token (anonymous server / dry run).
        assert!(resolve_auth_token(None, None, None).unwrap().is_none());
    }

    #[test]
    fn resolve_auth_token_absent_default_file_is_not_an_error_but_explicit_file_is() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("empty-data");
        fs::create_dir_all(&data_dir).unwrap();
        // A data dir with no auth-tokens/default falls through to None.
        assert!(
            resolve_auth_token(None, None, Some(&data_dir))
                .unwrap()
                .is_none()
        );

        // An explicit --auth-token-file that does not exist is a hard error:
        // the operator asked for it by name.
        let missing = dir.path().join("nope.txt");
        let err = resolve_auth_token(None, Some(&missing), None).unwrap_err();
        assert!(format!("{err:#}").contains("nope.txt"), "{err:#}");

        // An explicit --auth-token-file that is empty is also an error, rather
        // than silently sending no credential.
        let blank = dir.path().join("blank.txt");
        fs::write(&blank, "  \n\t").unwrap();
        let err = resolve_auth_token(None, Some(&blank), None).unwrap_err();
        assert!(format!("{err:#}").contains("empty"), "{err:#}");
    }

    #[tokio::test]
    async fn stdin_file_dash_matches_file_plan_enforces_cap_and_requires_manifest_on_apply() {
        let cli = Cli::try_parse_from([
            "ai-memory-importer",
            "external-conversation",
            "--file",
            "-",
            "--workspace",
            "default",
            "--no-handoff",
        ])
        .unwrap();
        match cli.command {
            Commands::ExternalConversation(parsed) => {
                assert_eq!(parsed.file, Path::new("-"));
                assert!(parsed.no_handoff);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let td = tempdir().unwrap();
        let file = write_conversation(td.path(), sample_conversation());
        let raw_bytes = fs::read(&file).unwrap();
        let from_file = plan_external_conversation(&file, "default", DEFAULT_SERVER_URL).unwrap();
        let from_stdin = plan_external_conversation_with_options(
            Path::new("-"),
            "default",
            DEFAULT_SERVER_URL,
            false,
            false,
            io::Cursor::new(raw_bytes.clone()),
        )
        .unwrap();

        assert_eq!(from_stdin.source_path, "-");
        assert_eq!(from_stdin.source_sha256, from_file.source_sha256);
        assert_eq!(from_stdin.stable_session_id, from_file.stable_session_id);
        assert_eq!(from_stdin.transcript_sha256, from_file.transcript_sha256);
        assert_eq!(
            serde_json::to_value(&from_stdin.events).unwrap(),
            serde_json::to_value(&from_file.events).unwrap()
        );

        // `--apply` still requires `--manifest-out <path>` with `--file -`.
        let missing_manifest = run_conversation_with_stdin(
            ConversationArgs {
                file: PathBuf::from("-"),
                workspace: Some("default".into()),
                server_url: DEFAULT_SERVER_URL.into(),
                auth: Default::default(),
                apply: true,
                manifest_out: None,
                create_destination: false,
                show_body: false,
                no_handoff: false,
                no_consolidate: false,
            },
            io::Cursor::new(raw_bytes.clone()),
        )
        .await
        .unwrap_err();
        assert!(
            missing_manifest
                .to_string()
                .contains("--apply requires --manifest-out"),
            "{missing_manifest:#}"
        );

        // Input-path equality check is skipped when `file == Path::new("-")`, while
        // live loopback replay writes the manifest cleanly.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut preflight, _) = listener.accept().unwrap();
            let (headers, _) = read_http_request(&mut preflight);
            assert!(
                headers.starts_with("GET /api/v1/workspaces/default/projects/memory-lab/pages ")
            );
            respond_json(&mut preflight, "200 OK", "[]");

            let (mut hook, _) = listener.accept().unwrap();
            let (headers, body) = read_http_request(&mut hook);
            assert!(headers.starts_with("POST /hook/batch "));
            let items: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(items.as_array().unwrap().len(), 5);
            respond_json(&mut hook, "200 OK", r#"{"accepted":5}"#);
        });
        let manifest = td.path().join("stdin-manifest.json");
        fs::write(&manifest, b"prior").unwrap();
        run_conversation_with_stdin(
            ConversationArgs {
                file: PathBuf::from("-"),
                workspace: Some("default".into()),
                server_url: format!("http://{address}"),
                auth: Default::default(),
                apply: true,
                manifest_out: Some(manifest.clone()),
                create_destination: false,
                show_body: false,
                no_handoff: false,
                no_consolidate: false,
            },
            io::Cursor::new(raw_bytes),
        )
        .await
        .unwrap();
        server.join().unwrap();
        let persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        assert_eq!(persisted["source_path"], "-");
        assert_eq!(persisted["status"], "imported");
        assert_eq!(persisted["accepted_events"], 5);

        // Stdin reader stops at `MAX_CONVERSATION_FILE_BYTES + 1` and fails closed.
        let oversized = vec![b' '; (MAX_CONVERSATION_FILE_BYTES + 512) as usize];
        let mut cursor = io::Cursor::new(oversized);
        let err = plan_external_conversation_with_options(
            Path::new("-"),
            "default",
            DEFAULT_SERVER_URL,
            false,
            false,
            &mut cursor,
        )
        .unwrap_err();
        assert!(err.to_string().contains("maximum"), "{err:#}");
        assert_eq!(cursor.position(), MAX_CONVERSATION_FILE_BYTES + 1);
    }

    #[tokio::test]
    async fn optional_rfc3339_timestamps_forward_occurred_at_and_preserve_ingest_keys() {
        let base_conv = sample_conversation();
        let mut stamped_v1 = sample_conversation();
        stamped_v1["started_at"] = "2026-12-02T10:00:00Z".into();
        stamped_v1["messages"][0]["occurred_at"] = "2026-12-02T10:00:01.123456Z".into();
        stamped_v1["messages"][1]["occurred_at"] = "2026-12-02T07:01:00-03:00".into();
        stamped_v1["ended_at"] = "2026-12-02T10:05:00+00:00".into();

        let mut stamped_v2 = stamped_v1.clone();
        stamped_v2["started_at"] = "2026-12-02T10:00:00.500Z".into();
        stamped_v2["messages"][0]["occurred_at"] = "2026-12-02T10:00:02Z".into();
        stamped_v2["messages"][1]["occurred_at"] = "2026-12-02T10:01:05Z".into();
        stamped_v2["messages"][2]["occurred_at"] = "2024-02-29T23:59:59Z".into();
        stamped_v2["ended_at"] = "2026-12-02T10:15:00Z".into();

        let plan_plain = plan_external_conversation_with_options(
            Path::new("-"),
            "default",
            DEFAULT_SERVER_URL,
            false,
            false,
            io::Cursor::new(serde_json::to_vec(&base_conv).unwrap()),
        )
        .unwrap();
        let plan_v1 = plan_external_conversation_with_options(
            Path::new("-"),
            "default",
            DEFAULT_SERVER_URL,
            false,
            false,
            io::Cursor::new(serde_json::to_vec(&stamped_v1).unwrap()),
        )
        .unwrap();
        let plan_v2 = plan_external_conversation_with_options(
            Path::new("-"),
            "default",
            DEFAULT_SERVER_URL,
            false,
            false,
            io::Cursor::new(serde_json::to_vec(&stamped_v2).unwrap()),
        )
        .unwrap();

        assert_eq!(plan_plain.transcript_sha256, plan_v1.transcript_sha256);
        assert_eq!(plan_v1.transcript_sha256, plan_v2.transcript_sha256);
        let keys_plain: Vec<_> = plan_plain.events.iter().map(|e| &e.ingest_key).collect();
        let keys_v1: Vec<_> = plan_v1.events.iter().map(|e| &e.ingest_key).collect();
        let keys_v2: Vec<_> = plan_v2.events.iter().map(|e| &e.ingest_key).collect();
        assert_eq!(keys_plain, keys_v1);
        assert_eq!(keys_v1, keys_v2);

        assert_eq!(
            plan_v1.events[0].body["occurred_at"],
            "2026-12-02T10:00:00Z"
        );
        assert_eq!(
            plan_v1.events[1].body["occurred_at"],
            "2026-12-02T10:00:01.123456Z"
        );
        assert_eq!(
            plan_v1.events[2].body["occurred_at"],
            "2026-12-02T07:01:00-03:00"
        );
        assert!(plan_v1.events[3].body.get("occurred_at").is_none());
        assert_eq!(
            plan_v1.events[4].body["occurred_at"],
            "2026-12-02T10:05:00+00:00"
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut preflight, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut preflight);
            respond_json(&mut preflight, "200 OK", "[]");

            let (mut hook, _) = listener.accept().unwrap();
            let (_, body) = read_http_request(&mut hook);
            let items: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(items[0]["body"]["occurred_at"], "2026-12-02T10:00:00Z");
            assert_eq!(
                items[1]["body"]["occurred_at"],
                "2026-12-02T10:00:01.123456Z"
            );
            assert_eq!(items[2]["body"]["occurred_at"], "2026-12-02T07:01:00-03:00");
            assert!(items[3]["body"].get("occurred_at").is_none());
            assert_eq!(items[4]["body"]["occurred_at"], "2026-12-02T10:05:00+00:00");
            respond_json(&mut hook, "200 OK", r#"{"accepted":5}"#);
        });
        let td = tempdir().unwrap();
        let manifest = td.path().join("ts-manifest.json");
        run_conversation_with_stdin(
            ConversationArgs {
                file: PathBuf::from("-"),
                workspace: Some("default".into()),
                server_url: format!("http://{address}"),
                auth: Default::default(),
                apply: true,
                manifest_out: Some(manifest),
                create_destination: false,
                show_body: false,
                no_handoff: false,
                no_consolidate: false,
            },
            io::Cursor::new(serde_json::to_vec(&stamped_v1).unwrap()),
        )
        .await
        .unwrap();
        server.join().unwrap();

        // Malformed, control-char, or secret timestamps fail before manifest or HTTP.
        let guard_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        guard_listener.set_nonblocking(true).unwrap();
        let guard_url = format!("http://{}", guard_listener.local_addr().unwrap());
        for bad_ts in [
            "",
            "not-a-timestamp",
            "2026-12-02",
            "2026-12-02T10:00:00",
            "2026-12-02 10:00:00Z",
            "2026-02-29T10:00:00Z",
            "2026-12-02T24:00:00Z",
            "2026-12-02T10:00:00+25:00",
            "2026-12-02T10:00:00.Z",
            "2026-12-02T10:00:00.1234567890Z",
            "2026-12-02T10:00:00Z\n",
            "\t2026-12-02T10:00:00Z",
            "2026-12-02T10:00:00Z\u{0007}",
            "sk-1234567890abcdefghijklmnop",
            &format!("2026-12-02T10:00:00.{}Z", "1".repeat(64)),
        ] {
            for target in ["started_at", "occurred_at", "ended_at"] {
                let mut invalid = sample_conversation();
                match target {
                    "started_at" => invalid["started_at"] = bad_ts.into(),
                    "occurred_at" => invalid["messages"][1]["occurred_at"] = bad_ts.into(),
                    "ended_at" => invalid["ended_at"] = bad_ts.into(),
                    _ => unreachable!(),
                }
                let rejected_manifest = td.path().join("rejected-ts-manifest.json");
                let err = run_conversation_with_stdin(
                    ConversationArgs {
                        file: PathBuf::from("-"),
                        workspace: Some("default".into()),
                        server_url: guard_url.clone(),
                        auth: Default::default(),
                        apply: true,
                        manifest_out: Some(rejected_manifest.clone()),
                        create_destination: false,
                        show_body: false,
                        no_handoff: false,
                        no_consolidate: false,
                    },
                    io::Cursor::new(serde_json::to_vec(&invalid).unwrap()),
                )
                .await
                .unwrap_err();
                let msg = format!("{err:#}");
                assert!(!msg.contains("abcdefghijklmnop"), "secret leaked: {msg}");
                assert!(!rejected_manifest.exists());
                assert!(guard_listener.accept().is_err());
            }
        }
    }

    #[tokio::test]
    async fn no_handoff_flag_sets_auto_handoff_zero_and_default_omits_it() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for expect_no_handoff in [false, true] {
                let (mut preflight, _) = listener.accept().unwrap();
                let _ = read_http_request(&mut preflight);
                respond_json(&mut preflight, "200 OK", "[]");

                let (mut hook, _) = listener.accept().unwrap();
                let (_, body) = read_http_request(&mut hook);
                let items: serde_json::Value = serde_json::from_slice(&body).unwrap();
                for item in items.as_array().unwrap() {
                    let parsed = Url::parse(item["url"].as_str().unwrap()).unwrap();
                    let query: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
                    if expect_no_handoff {
                        assert_eq!(query.get("auto_handoff").map(String::as_str), Some("0"));
                    } else {
                        assert!(!query.contains_key("auto_handoff"));
                    }
                }
                respond_json(&mut hook, "200 OK", r#"{"accepted":5}"#);
            }
        });

        let td = tempdir().unwrap();
        let payload = serde_json::to_vec(&sample_conversation()).unwrap();
        for (idx, no_handoff) in [false, true].into_iter().enumerate() {
            let manifest = td.path().join(format!("handoff-{idx}.json"));
            run_conversation_with_stdin(
                ConversationArgs {
                    file: PathBuf::from("-"),
                    workspace: Some("default".into()),
                    server_url: format!("http://{address}"),
                    auth: Default::default(),
                    apply: true,
                    manifest_out: Some(manifest),
                    create_destination: false,
                    show_body: false,
                    no_handoff,
                    no_consolidate: false,
                },
                io::Cursor::new(payload.clone()),
            )
            .await
            .unwrap();
        }
        server.join().unwrap();
    }

    #[test]
    fn no_consolidate_flag_sets_consolidate_zero_and_default_omits_it() {
        let td = tempdir().unwrap();
        let file = write_conversation(td.path(), sample_conversation());
        for no_consolidate in [false, true] {
            let plan = plan_external_conversation_with_options(
                &file,
                "default",
                DEFAULT_SERVER_URL,
                false,
                no_consolidate,
                io::empty(),
            )
            .unwrap();
            for event in &plan.events {
                let query: HashMap<_, _> = Url::parse(&event.url)
                    .unwrap()
                    .query_pairs()
                    .into_owned()
                    .collect();
                if no_consolidate {
                    assert_eq!(
                        query.get("consolidate").map(String::as_str),
                        Some("0"),
                        "{} event must carry consolidate=0 under --no-consolidate",
                        event.event
                    );
                } else {
                    assert!(
                        !query.contains_key("consolidate"),
                        "{} event must omit consolidate by default",
                        event.event
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn multi_chunk_hook_batch_delivers_in_order_with_session_end_last_and_stable_prefix_keys()
    {
        let build_chat = |count: usize, ended_at: &str| {
            let messages: Vec<_> = (0..count)
                .map(|i| {
                    serde_json::json!({
                        "role": if i % 2 == 0 { "user" } else { "assistant" },
                        "content": format!("Turn {i}: openbot transcript line"),
                        "occurred_at": format!("2026-12-02T12:{:02}:{:02}Z", (i / 60) % 60, i % 60),
                    })
                })
                .collect();
            serde_json::json!({
                "project": "openbot-app",
                "source": "openbot",
                "session_id": "chat-session-001",
                "started_at": "2026-12-02T12:00:00Z",
                "ended_at": ended_at,
                "messages": messages,
            })
        };

        // 1,000 messages succeed within the raised cap.
        let max_chat = build_chat(MAX_CONVERSATION_MESSAGES, "2026-12-02T14:00:00Z");
        let max_plan = plan_external_conversation_with_options(
            Path::new("-"),
            "default",
            DEFAULT_SERVER_URL,
            false,
            false,
            io::Cursor::new(serde_json::to_vec(&max_chat).unwrap()),
        )
        .unwrap();
        assert_eq!(max_plan.events.len(), MAX_CONVERSATION_MESSAGES + 2);

        // 300 messages -> 302 events -> 2 sequential `/hook/batch` requests (256 + 46).
        let chat_300 = build_chat(300, "2026-12-02T12:05:00Z");
        let plan_300 = plan_external_conversation_with_options(
            Path::new("-"),
            "default",
            DEFAULT_SERVER_URL,
            false,
            false,
            io::Cursor::new(serde_json::to_vec(&chat_300).unwrap()),
        )
        .unwrap();
        assert_eq!(plan_300.events.len(), 302);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut preflight, _) = listener.accept().unwrap();
            let (headers, _) = read_http_request(&mut preflight);
            assert!(
                headers.starts_with("GET /api/v1/workspaces/default/projects/openbot-app/pages ")
            );
            respond_json(&mut preflight, "200 OK", "[]");

            let (mut batch1, _) = listener.accept().unwrap();
            let (headers1, body1) = read_http_request(&mut batch1);
            assert!(headers1.starts_with("POST /hook/batch "));
            let items1: serde_json::Value = serde_json::from_slice(&body1).unwrap();
            let arr1 = items1.as_array().unwrap();
            assert_eq!(arr1.len(), 256);
            assert!(
                arr1[0]["url"]
                    .as_str()
                    .unwrap()
                    .contains("event=session-start")
            );
            assert!(
                !arr1
                    .iter()
                    .any(|item| { item["url"].as_str().unwrap().contains("event=session-end") })
            );
            assert_eq!(arr1[1]["body"]["prompt"], "Turn 0: openbot transcript line");
            assert_eq!(
                arr1[255]["body"]["prompt"],
                "Turn 254: openbot transcript line"
            );
            respond_json(&mut batch1, "200 OK", r#"{"accepted":256}"#);

            let (mut batch2, _) = listener.accept().unwrap();
            let (headers2, body2) = read_http_request(&mut batch2);
            assert!(headers2.starts_with("POST /hook/batch "));
            let items2: serde_json::Value = serde_json::from_slice(&body2).unwrap();
            let arr2 = items2.as_array().unwrap();
            assert_eq!(arr2.len(), 46);
            assert_eq!(
                arr2[0]["body"]["message"],
                "Turn 255: openbot transcript line"
            );
            assert_eq!(
                arr2[44]["body"]["message"],
                "Turn 299: openbot transcript line"
            );
            assert!(
                arr2[45]["url"]
                    .as_str()
                    .unwrap()
                    .contains("event=session-end"),
                "session-end must be last in the final batch"
            );
            respond_json(&mut batch2, "200 OK", r#"{"accepted":46}"#);
        });

        let td = tempdir().unwrap();
        let manifest = td.path().join("openbot-300.json");
        run_conversation_with_stdin(
            ConversationArgs {
                file: PathBuf::from("-"),
                workspace: Some("default".into()),
                server_url: format!("http://{address}"),
                auth: Default::default(),
                apply: true,
                manifest_out: Some(manifest.clone()),
                create_destination: false,
                show_body: false,
                no_handoff: false,
                no_consolidate: false,
            },
            io::Cursor::new(serde_json::to_vec(&chat_300).unwrap()),
        )
        .await
        .unwrap();
        server.join().unwrap();

        let persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        assert_eq!(persisted["status"], "imported");
        assert_eq!(persisted["planned_events"], 302);
        assert_eq!(persisted["accepted_events"], 302);

        // Growing transcript (300 -> 320 messages, updated ended_at): existing prefix
        // (`session-start` + 300 messages) keeps identical ingest_keys while `session-end`
        // gets a fresh generation key to trigger `ReEnd`.
        let chat_320 = build_chat(320, "2026-12-02T12:10:00Z");
        let plan_320 = plan_external_conversation_with_options(
            Path::new("-"),
            "default",
            DEFAULT_SERVER_URL,
            false,
            false,
            io::Cursor::new(serde_json::to_vec(&chat_320).unwrap()),
        )
        .unwrap();
        assert_eq!(plan_300.stable_session_id, plan_320.stable_session_id);
        assert_ne!(plan_300.transcript_sha256, plan_320.transcript_sha256);
        assert_eq!(
            plan_300.events[..301]
                .iter()
                .map(|e| &e.ingest_key)
                .collect::<Vec<_>>(),
            plan_320.events[..301]
                .iter()
                .map(|e| &e.ingest_key)
                .collect::<Vec<_>>(),
            "session-start and all 300 prefix messages must keep identical ingest_keys"
        );
        assert_ne!(
            plan_300.events.last().unwrap().ingest_key,
            plan_320.events.last().unwrap().ingest_key,
            "growing transcript must rotate session-end ingest_key for ReEnd"
        );

        // Partial failure on chunk 2 preserves chunk 1's accepted count and translates failed_index.
        let fail_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let fail_address = fail_listener.local_addr().unwrap();
        let fail_server = thread::spawn(move || {
            let (mut preflight, _) = fail_listener.accept().unwrap();
            let _ = read_http_request(&mut preflight);
            respond_json(&mut preflight, "200 OK", "[]");

            let (mut batch1, _) = fail_listener.accept().unwrap();
            let _ = read_http_request(&mut batch1);
            respond_json(&mut batch1, "200 OK", r#"{"accepted":256}"#);

            let (mut batch2, _) = fail_listener.accept().unwrap();
            let _ = read_http_request(&mut batch2);
            respond_json(&mut batch2, "200 OK", r#"{"accepted":4,"failed_index":4}"#);
        });
        let fail_manifest = td.path().join("openbot-300-fail.json");
        let err = run_conversation_with_stdin(
            ConversationArgs {
                file: PathBuf::from("-"),
                workspace: Some("default".into()),
                server_url: format!("http://{fail_address}"),
                auth: Default::default(),
                apply: true,
                manifest_out: Some(fail_manifest.clone()),
                create_destination: false,
                show_body: false,
                no_handoff: false,
                no_consolidate: false,
            },
            io::Cursor::new(serde_json::to_vec(&chat_300).unwrap()),
        )
        .await
        .unwrap_err();
        fail_server.join().unwrap();
        assert!(
            err.to_string().contains("failed_index=Some(260)"),
            "{err:#}"
        );
        let failed_persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(&fail_manifest).unwrap()).unwrap();
        assert_eq!(failed_persisted["status"], "failed");
        assert_eq!(failed_persisted["accepted_events"], 260);
    }
}
