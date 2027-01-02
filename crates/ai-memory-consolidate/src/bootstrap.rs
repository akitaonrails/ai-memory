//! Pre-load an existing project's history into the wiki.
//!
//! The use case: a developer has been working on a project for
//! months. They install ai-memory today. The wiki is empty. The
//! first few sessions are net-zero (you're populating, not
//! retrieving) because none of the project's prior decisions /
//! gotchas / architecture notes are in ai-memory yet — even though
//! they're written down in `git log`, README, `docs/`, and module
//! doc-comments.
//!
//! `bootstrap` does a one-shot LLM-summarisation of those sources
//! into seed wiki pages so the project starts with warm context.
//! Pages are tagged `bootstrapped_at: <ts>` in their frontmatter so
//! a future lint pass can treat them as lower-confidence than
//! session-grown pages if needed.
//!
//! ## Cost model
//!
//! Input is capped via `max_input_tokens` (CLI default 150k). We
//! estimate token count locally at chars/4 and drop lower-priority
//! sources first when over budget. Large bundles are split into
//! sequential LLM chunks (`chunk_input_tokens`, default 24k) so
//! provider context limits are not exceeded.
//!
//! ## Idempotency
//!
//! First write produces `<wiki>/<workspace>/<project>/bootstrap.md`
//! recording the run (timestamp, source counts, generated page count).
//! Re-running refuses unless `--force` is passed. The user can always
//! delete the manifest (and the generated pages) to reset.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ai_memory_core::{PagePath, ProjectId, Sanitizer, Tier, WorkspaceId};
use ai_memory_llm::{
    ChatMessage, ChatRequest, LlmError, LlmOperationId, LlmProvider, LlmSubject, LlmWorkload, Role,
    complete_structured_with_operation_id,
};
use ai_memory_store::ReaderPool;
use ai_memory_wiki::{Wiki, WritePageRequest};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::path_sanitize::{redact_credential_segments, slugify_page_path};

/// Rough characters-per-token estimate used for budget enforcement.
/// 4 is the standard heuristic for English prose (cl100k, gpt-4
/// tokenizer family). Don't rely on it for billing math — it's
/// only used to decide which sources to drop.
const CHARS_PER_TOKEN: usize = 4;

/// Share of a token budget that bootstrap fills, by its own estimate.
///
/// [`CHARS_PER_TOKEN`] undercounts denser text: non-English prose and source
/// code measured about 40% above a bytes ÷ 4 estimate on real tokenizers
/// (#884). Filling only 80% of `--max-input-tokens` and `--chunk-input-tokens`
/// keeps a bundle the estimate calls a fit inside the provider's window,
/// the same default consolidation uses for this undercount.
const ESTIMATE_BUDGET_PERCENT: usize = 80;

/// `budget` shrunk by [`ESTIMATE_BUDGET_PERCENT`].
pub(crate) const fn with_estimate_margin(budget: usize) -> usize {
    budget.saturating_mul(ESTIMATE_BUDGET_PERCENT) / 100
}

/// Errors returned from [`Bootstrap::run`].
#[derive(Debug, Error)]
pub enum BootstrapError {
    /// Project repo path doesn't exist or isn't a git repo.
    #[error("repo path {0} is not a git repository")]
    NotARepo(PathBuf),
    /// The project already has a `bootstrap.md` manifest. Re-run with
    /// `--force` to overwrite.
    #[error(
        "this project is already bootstrapped (its bootstrap manifest already exists). \
         Pass --force to re-run."
    )]
    AlreadyBootstrapped,
    /// All source categories were excluded; nothing to do.
    #[error("no input sources selected; remove at least one --exclude-* flag")]
    NoSources,
    /// LLM call failed.
    #[error(transparent)]
    Llm(#[from] ai_memory_llm::LlmError),
    /// Wiki write failed.
    #[error(transparent)]
    Wiki(#[from] ai_memory_wiki::WikiError),
    /// Store read failed (used by the idempotency check).
    #[error(transparent)]
    Store(#[from] ai_memory_store::StoreError),
    /// Cross-scope link validation could not resolve a named scope (a real
    /// store failure — a merely absent scope is de-linked, not an error).
    #[error(transparent)]
    Scope(#[from] ai_memory_store::ScopeResolutionError),
    /// IO error (reading docs, walking the repo, …).
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// libgit2 error from git_log() reading the commit history.
    #[error(transparent)]
    Git(#[from] git2::Error),
    /// `--since` is not one of the forms bootstrap can read.
    #[error(
        "unsupported --since value {0:?}; use \"N days ago\", \"N weeks ago\", \
         \"N months ago\", \"N years ago\" or YYYY-MM-DD"
    )]
    InvalidSince(String),
}

/// What kind of source we collected text from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// A line summary of one commit.
    GitCommit,
    /// The repo root's README.md.
    Readme,
    /// A file under `docs/`.
    DocFile,
    /// Module-level `//!` doc-comments at the top of a `.rs` file.
    ModuleHeader,
    /// CLAUDE.md / AGENTS.md / similar project-rules file.
    ProjectRules,
}

impl SourceKind {
    /// Drop priority — sources with higher numeric priority are
    /// dropped FIRST when over budget. (We keep the most valuable
    /// inputs and shed the noise.)
    #[must_use]
    pub const fn drop_priority(self) -> u8 {
        match self {
            // Project rules are usually small but very high-signal —
            // always keep.
            Self::ProjectRules => 0,
            // README is the single most useful project doc.
            Self::Readme => 1,
            // docs/ second.
            Self::DocFile => 2,
            // Recent git commits keep.
            Self::GitCommit => 3,
            // Module headers are nice-to-have; first to drop.
            Self::ModuleHeader => 4,
        }
    }
}

/// One unit of source text fed to the LLM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapSource {
    /// Origin (used for prioritisation when over budget).
    pub kind: SourceKind,
    /// A short label, included in the LLM prompt to help the model
    /// distinguish sources. Examples: "git: feat: …", "README".
    pub label: String,
    /// The full text content fed to the LLM.
    pub text: String,
}

impl BootstrapSource {
    /// Estimated token count via chars/4.
    #[must_use]
    pub fn estimated_tokens(&self) -> usize {
        (self.label.len() + self.text.len() + 16).div_ceil(CHARS_PER_TOKEN)
    }
}

/// LLM-produced page describing one bootstrap output.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct BootstrapPage {
    /// Relative wiki path. Use the conventions:
    /// - `concepts/<slug>.md` for evergreen architectural notes
    /// - `decisions/0001-<slug>.md` for ADR-shaped commits
    /// - `gotchas/<slug>.md` for failure-mode notes
    pub path: String,
    /// Page title (renders as H1).
    pub title: String,
    /// Markdown body. Don't include the frontmatter — we add it.
    pub body_markdown: String,
    /// Up to ~5 short tags.
    #[serde(default)]
    pub tags: Vec<String>,
}

/// LLM structured output: a batch of bootstrap pages.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct BootstrapBatch {
    /// Pages to create.
    ///
    /// Defaulted because a chunk legitimately has nothing to add: later
    /// chunks receive the paths earlier ones already wrote, so a model
    /// that judges the material covered answers with a rationale and no
    /// `pages` key. Anthropic's `tool_use` schema does not enforce
    /// required fields the way OpenAI's `strict: true` does, so that
    /// answer reaches serde — and without a default it aborts the whole
    /// multi-chunk run, discarding every page the earlier chunks paid for.
    #[serde(default)]
    pub pages: Vec<BootstrapPage>,
    /// Brief one-paragraph note about what was processed, surfaced
    /// in the wiki/bootstrap.md manifest + the auto-commit message.
    #[serde(default)]
    pub rationale: String,
}

/// Per-kind breakdown of what was actually sent to the LLM. Lets the
/// CLI surface "we loaded 23 commits + the README + 8 docs" rather
/// than a single opaque sources-count, so the user can calibrate
/// what ai-memory actually saw vs. didn't.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SourceCounts {
    /// Number of git-commit summaries kept.
    pub git_commits: usize,
    /// 1 if the README was kept, else 0.
    pub readme: usize,
    /// Number of `docs/**/*.md` files kept.
    pub doc_files: usize,
    /// Number of Rust `//!` module headers kept.
    pub module_headers: usize,
    /// Number of CLAUDE.md / AGENTS.md style rule files kept.
    pub project_rules: usize,
}

impl SourceCounts {
    /// Tally from the post-prune source list.
    #[must_use]
    pub fn from_sources(sources: &[BootstrapSource]) -> Self {
        let mut c = Self::default();
        for s in sources {
            match s.kind {
                SourceKind::GitCommit => c.git_commits += 1,
                SourceKind::Readme => c.readme += 1,
                SourceKind::DocFile => c.doc_files += 1,
                SourceKind::ModuleHeader => c.module_headers += 1,
                SourceKind::ProjectRules => c.project_rules += 1,
            }
        }
        c
    }
}

/// Outcome reported back to the CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapOutcome {
    /// Number of sources collected (before any budget pruning).
    pub sources_collected: usize,
    /// Number of sources actually sent to the LLM (after pruning).
    pub sources_sent: usize,
    /// Number of sources dropped to stay under `max_input_tokens`.
    pub sources_dropped: usize,
    /// Per-kind breakdown of what was sent to the LLM.
    pub sources_by_kind: SourceCounts,
    /// Token budget used by the chosen sources (best-effort estimate).
    pub estimated_input_tokens: usize,
    /// Pages written to the wiki (empty if dry_run).
    pub pages_written: Vec<String>,
    /// One-paragraph LLM-authored summary, mirrored into the manifest.
    pub rationale: String,
    /// True when the operation skipped the LLM call entirely.
    pub dry_run: bool,
    /// Number of LLM calls made (1 when chunking is off or unnecessary).
    #[serde(default)]
    pub llm_chunks: usize,
    /// Non-fatal scope-manifest repair warning supplied by the admin transport.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_warning: Option<String>,
}

/// Bootstrap configuration. Built by the CLI from `BootstrapArgs`
/// after resolving auto-detect defaults (repo path, workspace, etc.)
/// to concrete values.
#[derive(Debug, Clone)]
pub struct BootstrapConfig {
    /// Natural language for generated prose; `None` follows the input (#2185).
    pub output_language: Option<String>,
    /// Project repo root on the client's filesystem. Used by
    /// [`Bootstrap::run`]'s client-side [`collect_sources`] call.
    /// Ignored by [`Bootstrap::process_sources`] — sources arrive
    /// pre-collected on the server-side path.
    pub repo_path: PathBuf,
    /// Workspace identifier the generated pages belong to.
    pub workspace_id: WorkspaceId,
    /// Project identifier the generated pages belong to.
    pub project_id: ProjectId,
    /// Token budget for LLM input; lower-priority sources are
    /// dropped first when over budget.
    pub max_input_tokens: usize,
    /// Max estimated input tokens per LLM call. When the pruned
    /// bundle exceeds this, sources are split into sequential chunks
    /// (each call stays within provider context). `0` disables chunking.
    pub chunk_input_tokens: usize,
    /// Original source count before client-side prune (when the CLI
    /// pre-trims the POST body). `None` → use the incoming vec length.
    pub sources_collected: Option<usize>,
    /// Include git-commit history.
    pub include_git: bool,
    /// Include `README.md` at the repo root.
    pub include_readme: bool,
    /// Include `docs/**/*.md`.
    pub include_docs: bool,
    /// Include Rust `//!` module-level doc-comments.
    pub include_code: bool,
    /// git-log `--since` filter; supports "N days ago" / "N weeks ago" /
    /// "N months ago" / "N years ago" / YYYY-MM-DD.
    pub since: Option<String>,
    /// Collect + estimate + prompt, but DON'T call the LLM and
    /// DON'T write to the wiki. Useful for pre-flight verification.
    pub dry_run: bool,
    /// Allow re-running even when `wiki/bootstrap.md` already exists.
    pub force: bool,
    /// Resume an interrupted bootstrap: reuse the chunks already completed
    /// for the same sources (via durable per-chunk progress, #621) instead
    /// of re-calling the LLM for them.
    pub resume: bool,
}

/// Bootstrap driver. Holds the LLM provider + wiki handle + reader
/// pool needed to ingest sources, summarise them, and write the
/// generated pages.
pub struct Bootstrap {
    /// Reader pool used by the idempotency check.
    pub reader: ReaderPool,
    /// Wiki handle the generated pages are written through.
    pub wiki: Wiki,
    /// LLM provider used to summarise sources into pages.
    pub llm: Arc<dyn LlmProvider>,
    /// Writer handle used to record + reuse durable per-chunk progress (#621).
    pub writer: ai_memory_store::WriterHandle,
}

/// Maximum attempts (initial + retries) for one bootstrap chunk's LLM call.
const BOOTSTRAP_CHUNK_MAX_ATTEMPTS: u32 = 3;
/// Fixed, short delay between chunk retries. Deliberately not tenacity-style
/// escalating backoff — see the cognee #2840 lesson in `ai-memory-llm`.
const BOOTSTRAP_CHUNK_RETRY_DELAY: Duration = Duration::from_secs(2);
/// Ceiling on a provider-requested wait, the same one the remote embedders
/// apply to `Retry-After` (#1397), so one bad hint cannot park a run.
const BOOTSTRAP_CHUNK_MAX_RETRY_AFTER: Duration = Duration::from_secs(32);

/// Wait before retrying a chunk after `err`. A provider that names its own
/// delay is waited for, up to [`BOOTSTRAP_CHUNK_MAX_RETRY_AFTER`]: retrying
/// sooner than a rate-limited provider asked only spends the attempt on
/// another `429`. Without a hint the fixed `fallback` applies, as before.
fn chunk_retry_wait(err: &LlmError, fallback: Duration) -> Duration {
    err.retry_after()
        .map_or(fallback, |hint| hint.min(BOOTSTRAP_CHUNK_MAX_RETRY_AFTER))
}

/// Run one chunk's structured LLM call with a short, bounded retry.
///
/// A chunk that fails on a *transient* error ([`LlmError::is_transient`] —
/// `429`, any `5xx`, or a transport timeout/connect failure) would otherwise
/// abort the whole multi-chunk run and discard every earlier chunk's pages
/// (they live only in the in-memory accumulator). The reporter's own bootstrap
/// runs died repeatedly this way to provider `520`s and connection resets
/// (#617). A few short retries turn those into a completed run; deterministic
/// failures (auth, schema, a `4xx`, bad JSON) are not retried — they would only
/// burn another expensive call.
async fn complete_chunk_with_retry(
    llm: &(dyn LlmProvider + 'static),
    request: ChatRequest,
    subject: LlmSubject,
    retry_delay: Duration,
) -> Result<BootstrapBatch, LlmError> {
    let mut attempt = 1;
    let operation_id = LlmOperationId::for_workload(LlmWorkload::Bootstrap).with_subject(subject);
    loop {
        match complete_structured_with_operation_id::<BootstrapBatch>(
            llm,
            request.clone(),
            operation_id.clone(),
        )
        .await
        {
            Ok(batch) => return Ok(batch),
            Err(e) if attempt < BOOTSTRAP_CHUNK_MAX_ATTEMPTS && e.is_transient() => {
                let wait = chunk_retry_wait(&e, retry_delay);
                warn!(
                    attempt,
                    max = BOOTSTRAP_CHUNK_MAX_ATTEMPTS,
                    wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
                    error = %e,
                    "bootstrap chunk hit a transient LLM error; retrying shortly",
                );
                tokio::time::sleep(wait).await;
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Deterministic fingerprint of a bootstrap run's inputs, used to key durable
/// per-chunk progress (#621).
///
/// Chunking is a pure function of the pruned source set + budget, so hashing
/// `(workspace, project, chunk_budget, every chunk's every source's label +
/// text)` is enough to detect "this is the same run" — a resume only reuses
/// progress when the inputs are byte-identical; anything else (new commits,
/// a different budget) re-chunks and starts fresh rather than risking a
/// mismatched seed.
#[must_use]
pub fn bootstrap_fingerprint(
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    chunk_budget: usize,
    chunks: &[Vec<BootstrapSource>],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(workspace_id.to_string().as_bytes());
    hasher.update([0u8]);
    hasher.update(project_id.to_string().as_bytes());
    hasher.update([0u8]);
    hasher.update(chunk_budget.to_le_bytes());
    for chunk in chunks {
        hasher.update(b"|chunk|");
        for source in chunk {
            hasher.update(source.label.as_bytes());
            hasher.update([0u8]);
            hasher.update(source.text.as_bytes());
            hasher.update([0u8]);
        }
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

impl Bootstrap {
    /// Process pre-collected sources end-to-end: prune to budget,
    /// call the LLM, write pages, return the outcome. Server-side
    /// entry point — does NOT collect from disk.
    ///
    /// # Errors
    /// Propagates [`BootstrapError`] for any of: LLM failure, wiki
    /// write failure, or already-bootstrapped (without `--force`).
    pub async fn process_sources(
        &self,
        cfg: &BootstrapConfig,
        sources: Vec<BootstrapSource>,
    ) -> Result<BootstrapOutcome, BootstrapError> {
        // ---- idempotency check ------------------------------------
        // Check whether bootstrap.md already exists on disk in the per-project
        // directory. If it parses cleanly, this project was bootstrapped before.
        if !cfg.force {
            let manifest_path =
                PagePath::new("bootstrap.md").expect("hard-coded manifest path is valid");
            if self
                .wiki
                .read_page_async(cfg.workspace_id, cfg.project_id, &manifest_path)
                .await
                .is_ok()
            {
                return Err(BootstrapError::AlreadyBootstrapped);
            }
        }

        if sources.is_empty() {
            return Err(BootstrapError::NoSources);
        }

        let incoming = sources.len();
        let (kept, _prune_internal, est_tokens) =
            prune_sources_to_budget(sources, cfg.max_input_tokens);
        if kept.is_empty() {
            return Err(BootstrapError::NoSources);
        }
        let (collected, sources_sent, sources_dropped) =
            bootstrap_source_counts(incoming, cfg.sources_collected, &kept);
        info!(
            collected,
            sources_sent,
            sources_dropped,
            est_tokens,
            "bootstrap sources prioritised + budget-capped",
        );

        let kept_counts = SourceCounts::from_sources(&kept);
        let chunk_budget = effective_chunk_budget(cfg.chunk_input_tokens, cfg.max_input_tokens);

        // ---- dry run early-exits before the LLM call --------------
        if cfg.dry_run {
            return Ok(BootstrapOutcome {
                sources_collected: collected,
                sources_sent,
                sources_dropped,
                sources_by_kind: kept_counts,
                estimated_input_tokens: est_tokens,
                pages_written: Vec::new(),
                rationale: "(dry-run; LLM not invoked)".to_string(),
                dry_run: true,
                manifest_warning: None,
                llm_chunks: plan_bootstrap_chunks(kept.clone(), chunk_budget).len(),
            });
        }

        // ---- LLM call(s) — chunked when over chunk_input_tokens ----
        let chunks = plan_bootstrap_chunks(kept, chunk_budget);
        let llm_chunks = chunks.len();
        info!(llm_chunks, chunk_budget, "bootstrap LLM chunk plan",);

        let fingerprint =
            bootstrap_fingerprint(cfg.workspace_id, cfg.project_id, chunk_budget, &chunks);

        let mut pages_by_path = std::collections::BTreeMap::new();
        let mut rationales = Vec::with_capacity(llm_chunks);
        let mut completed: std::collections::HashSet<usize> = std::collections::HashSet::new();

        if cfg.resume {
            let recorded = self
                .writer
                .load_bootstrap_progress(fingerprint.clone())
                .await?;
            // Adopt only the CONTIGUOUS prefix of completed chunks (0, 1, 2, …).
            // Each chunk's output depends on the pages the earlier chunks wrote,
            // in order (`prior` below), so reusing a later chunk while an earlier
            // one is missing — a gap left by a crash, or an unreadable row —
            // would seed it with context a clean run never had, and a resumed run
            // must not diverge from a fresh one (#635). Records arrive ordered by
            // chunk_index; stop at the first gap or unreadable row and re-run
            // everything from there (the re-run overwrites the stale later rows).
            for (expected, record) in recorded.into_iter().enumerate() {
                if record.chunk_index as usize != expected {
                    break;
                }
                let pages: Vec<BootstrapPage> = match serde_json::from_str(&record.pages_json) {
                    Ok(pages) => redact_bootstrap_page_paths(pages, self.wiki.sanitizer()),
                    Err(e) => {
                        warn!(
                            chunk = record.chunk_index,
                            error = %e,
                            "unreadable bootstrap progress row; re-running from this chunk on"
                        );
                        break;
                    }
                };
                for page in pages {
                    insert_bootstrap_page(
                        &mut pages_by_path,
                        page,
                        record.chunk_index as usize + 1,
                    );
                }
                rationales.push(record.rationale);
                completed.insert(record.chunk_index as usize);
            }
            if !completed.is_empty() {
                info!(
                    resumed_chunks = completed.len(),
                    total = llm_chunks,
                    "bootstrap resuming from durable per-chunk progress",
                );
            }
        }

        let subject =
            crate::llm_subject::scope(&self.reader, cfg.workspace_id, Some(cfg.project_id)).await;
        for (idx, chunk) in chunks.iter().enumerate() {
            if completed.contains(&idx) {
                debug!(
                    chunk = idx + 1,
                    "bootstrap chunk already completed; skipping LLM call"
                );
                continue;
            }
            let mut prior: Vec<String> = pages_by_path.keys().cloned().collect();
            prior.sort_unstable();
            let prior_refs: Vec<&str> = prior.iter().map(String::as_str).collect();
            let mut request =
                build_chunk_request(chunk, idx + 1, llm_chunks, chunk_budget, &prior_refs);
            request.system = Some(crate::with_output_language(
                SYSTEM_PROMPT,
                cfg.output_language.as_deref(),
            ));
            info!(
                chunk = idx + 1,
                total = llm_chunks,
                sources = chunk.len(),
                est_tokens = chunk
                    .iter()
                    .map(BootstrapSource::estimated_tokens)
                    .sum::<usize>(),
                "bootstrap LLM chunk",
            );
            let batch: BootstrapBatch = complete_chunk_with_retry(
                &*self.llm,
                request,
                subject.clone(),
                BOOTSTRAP_CHUNK_RETRY_DELAY,
            )
            .await?;
            // Durable progress is a store write of model text, so it passes the
            // same privacy strip the page write applies (GHSA-6fpm-xh8x-r46x).
            // Scrub the fields, not the serialized JSON, so the record stays
            // parseable for a resumed run.
            let batch = scrub_bootstrap_batch(batch, self.wiki.sanitizer());

            let pages_json = serde_json::to_string(&batch.pages).unwrap_or_else(|_| "[]".into());
            self.writer
                .record_bootstrap_chunk(
                    fingerprint.clone(),
                    idx as u32,
                    pages_json,
                    batch.rationale.clone(),
                )
                .await?;

            rationales.push(batch.rationale);
            for page in batch.pages {
                insert_bootstrap_page(&mut pages_by_path, page, idx + 1);
            }
        }

        let merged_pages: Vec<BootstrapPage> = pages_by_path.into_values().collect();
        let rationale = merge_chunk_rationales(rationales, llm_chunks);

        // ---- write pages ------------------------------------------
        let now = Timestamp::now();
        let mut requests = Vec::with_capacity(merged_pages.len() + 1);
        let mut written_paths = Vec::with_capacity(merged_pages.len() + 1);
        for page in &merged_pages {
            // Sanitize before validating: a model-produced path with a
            // Windows-illegal character (e.g. `:`) is otherwise valid per
            // `PagePath::new`, so it would enter the batch and only fail
            // later at `ensure_portable` inside `apply_batch` — which is
            // atomic and would then lose every other page in the run (#847).
            // The credential rename already ran on the model's path when the
            // chunk was scrubbed; run it again on the slug, before
            // `PagePath::new` and `ensure_portable`, whose errors repeat it.
            let Some(cleaned) = redact_credential_segments(
                &slugify_page_path(&page.path),
                &page.title,
                &page.body_markdown,
                self.wiki.sanitizer(),
            ) else {
                warn!("skipping bootstrap page whose path carries a credential");
                continue;
            };
            let path = match PagePath::new(&cleaned) {
                Ok(p) => p,
                Err(e) => {
                    warn!(path = %page.path, error = %e, "skipping bootstrap page with invalid path");
                    continue;
                }
            };
            // Final guard for whatever slugify can't fix (dot-segments,
            // reserved DOS device names, `.git`, ...); skip rather than
            // abort the whole batch.
            if let Err(e) = path.ensure_portable() {
                warn!(path = %page.path, error = %e, "skipping bootstrap page with invalid path");
                continue;
            }
            written_paths.push(path.as_str().to_string());
            requests.push(WritePageRequest {
                workspace_id: cfg.workspace_id,
                project_id: cfg.project_id,
                path,
                frontmatter: build_frontmatter(&page.title, &page.tags, now),
                body: page.body_markdown.clone(),
                tier: Tier::Semantic,
                pinned: false,
                title: Some(page.title.clone()),
                admission_ctx: None,
                author_id: None,
                actor: ai_memory_core::ActorContext::anonymous(),
                evidence: Vec::new(),
                trust_class: None,
            });
        }
        // Plus the manifest itself.
        let manifest_body = render_manifest_body(ManifestRender {
            now,
            sources_collected: collected,
            sources_sent,
            sources_dropped,
            est_tokens,
            rationale: &rationale,
            pages: &written_paths,
            llm_chunks,
        });
        requests.push(WritePageRequest {
            workspace_id: cfg.workspace_id,
            project_id: cfg.project_id,
            path: PagePath::new("bootstrap.md").expect("static path"),
            frontmatter: serde_json::json!({
                "title": "Bootstrap manifest",
                "tier": "semantic",
                "bootstrapped_at": now.to_string(),
                "tags": ["bootstrap", "manifest"],
            }),
            body: manifest_body,
            tier: Tier::Semantic,
            pinned: true,
            title: Some("Bootstrap manifest".into()),
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        });

        // #1218: de-link any cross-scope wikilink the model invented before
        // the write — same guard the consolidation apply paths run, so a
        // bootstrap page cannot mint a dangling cross-project edge either.
        // In-memory rewrite only; `apply_batch` stays the single atomic write.
        let unresolved = {
            let pages: Vec<(&PagePath, &str, &serde_json::Value)> = requests
                .iter()
                .map(|req| (&req.path, req.body.as_str(), &req.frontmatter))
                .collect();
            crate::link_guard::unresolved_generated_links(
                &self.reader,
                cfg.workspace_id,
                cfg.project_id,
                &pages,
            )
            .await?
        };
        if !unresolved.is_empty() {
            for req in &mut requests {
                req.body = crate::link_guard::delink_body(&req.body, &req.path, &unresolved.body)
                    .into_owned();
                crate::link_guard::prune_relations(&mut req.frontmatter, &unresolved.relations);
            }
        }

        let _ids = self.wiki.apply_batch(requests).await?;
        if let Err(e) = self
            .wiki
            .commit_all_async(format!(
                "bootstrap: {llm_chunks} LLM chunk(s), ingested {collected} sources, wrote {} pages",
                written_paths.len() + 1,
            ))
            .await
        {
            warn!(error = %e, "bootstrap auto-commit failed");
        }

        // Best-effort: the run already succeeded (pages are written), so a
        // failure here must not fail the whole run — it would just leave
        // stale progress rows that a future `--resume` on an unrelated
        // fingerprint never sees anyway.
        if let Err(e) = self.writer.clear_bootstrap_progress(fingerprint).await {
            warn!(error = %e, "failed to clear bootstrap progress after a successful run");
        }

        // Manifest is the last entry but conceptually first; list it.
        let mut out_paths = written_paths.clone();
        out_paths.push("bootstrap.md".to_string());

        Ok(BootstrapOutcome {
            sources_collected: collected,
            sources_sent,
            sources_dropped,
            sources_by_kind: kept_counts,
            estimated_input_tokens: est_tokens,
            pages_written: out_paths,
            rationale,
            dry_run: false,
            llm_chunks,
            manifest_warning: None,
        })
    }

    /// Convenience wrapper that collects sources from disk then runs
    /// [`Self::process_sources`]. Used by tests and any direct caller
    /// that has filesystem access.
    ///
    /// # Errors
    /// Propagates [`BootstrapError`] from either collection or processing.
    pub async fn run(&self, cfg: &BootstrapConfig) -> Result<BootstrapOutcome, BootstrapError> {
        let sources = collect_sources(
            &cfg.repo_path,
            cfg.since.as_deref(),
            cfg.include_git,
            cfg.include_readme,
            cfg.include_docs,
            cfg.include_code,
        )?;
        self.process_sources(cfg, sources).await
    }
}

// --------------------------------------------------------------------
// Source collection
// --------------------------------------------------------------------

/// Collect sources from a project repo on disk. IO-only — no LLM,
/// no store, no wiki. The CLI calls this before posting the bundle
/// to the server; the server's own bootstrap-route handler does NOT
/// call this (the server can't see the caller's filesystem).
///
/// # Errors
/// Returns [`BootstrapError`] when the repo path is invalid, files
/// can't be read, or the git history can't be walked.
pub fn collect_sources(
    repo_path: &std::path::Path,
    since: Option<&str>,
    include_git: bool,
    include_readme: bool,
    include_docs: bool,
    include_code: bool,
) -> Result<Vec<BootstrapSource>, BootstrapError> {
    if let Some(s) = since {
        let _ =
            parse_since_to_epoch(s).ok_or_else(|| BootstrapError::InvalidSince(s.to_string()))?;
    }
    let mut sources = Vec::<BootstrapSource>::new();
    if include_git {
        sources.extend(collect_git_commits(repo_path, since)?);
    }
    if include_readme {
        sources.extend(collect_readme(repo_path)?);
    }
    if include_docs {
        sources.extend(collect_docs(repo_path)?);
    }
    if include_code {
        sources.extend(collect_rust_module_headers(repo_path)?);
    }
    // Project-rules files (CLAUDE.md / AGENTS.md) are always collected —
    // they're the highest-signal input and very small.
    sources.extend(collect_project_rules(repo_path)?);
    Ok(sources)
}

/// Walk up from `start` looking for the nearest `.git` and return
/// the repo root path. Pure libgit2 (no `git` binary required), so
/// the slim runtime container can resolve repo roots too.
///
/// # Errors
/// Returns `BootstrapError::NotARepo` when no repository is found
/// at or above `start`.
pub fn discover_repo_root(start: &Path) -> Result<PathBuf, BootstrapError> {
    let repo = git2::Repository::discover(start)
        .map_err(|_| BootstrapError::NotARepo(start.to_path_buf()))?;
    // `path()` returns the .git dir; the workdir is the parent unless
    // it's a bare repo (which bootstrap doesn't support anyway).
    repo.workdir()
        .map(Path::to_path_buf)
        .ok_or_else(|| BootstrapError::NotARepo(start.to_path_buf()))
}

/// Whether git ignores `path` in the repository containing it; `None`
/// outside any repository, or when the path cannot be related to the
/// repository's working directory. Lets an installer that writes a file
/// inside a checkout warn when a commit could pick it up. Honors the
/// repository's `.gitignore` files, `.git/info/exclude`, and the global
/// excludes file, like `git check-ignore`.
#[must_use]
pub fn path_is_git_ignored(path: &Path) -> Option<bool> {
    let parent = path.parent()?;
    let name = path.file_name()?;
    let repo = git2::Repository::discover(parent).ok()?;
    let workdir = repo.workdir()?;
    // libgit2 wants a workdir-relative path. Canonicalize both sides so a
    // symlinked prefix (`/var` vs `/private/var` on macOS) or Windows'
    // `\\?\` verbatim form on only one of them still strips.
    let dir = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let workdir = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());
    let relative = dir.strip_prefix(&workdir).ok()?.join(name);
    repo.is_path_ignored(relative).ok()
}

/// URLs of the `upstream` and `origin` remotes of the repository containing
/// `start`, for resolving its repository identity (#708).
///
/// Only those two names are read. Remote names are personal, so picking some
/// other one would give the same repository a different identity per person;
/// see `ai_memory_core::repository_identity`. A linked worktree reads the
/// main repository's remotes, which it shares. `(None, None)` when `start` is
/// not inside a repository.
#[must_use]
pub fn read_identity_remotes(start: &Path) -> (Option<String>, Option<String>) {
    let Ok(repo) = git2::Repository::discover(start) else {
        return (None, None);
    };
    let url = |name: &str| {
        repo.find_remote(name)
            .ok()
            .and_then(|remote| remote.url().ok().map(str::to_owned))
    };
    (url("upstream"), url("origin"))
}

/// Like [`discover_repo_root`], but when `start` is inside a git
/// worktree the function follows the `.git` commondir pointer back to
/// the **main** repository root rather than returning the worktree's
/// own working directory.
///
/// This is the right choice when the caller needs a stable identity
/// for the repository (e.g. deriving a project name) — all worktrees
/// of the same repo should resolve to the same root.
///
/// # Errors
/// Returns `BootstrapError::NotARepo` when no repository is found
/// at or above `start`.
pub fn discover_main_repo_root(start: &Path) -> Result<PathBuf, BootstrapError> {
    let repo = match git2::Repository::discover(start) {
        Ok(repo) => repo,
        Err(_) => return discover_main_repo_root_fallback(start),
    };
    // Bare repos have no working directory; `commondir()` IS the repo root
    // (there is no `.git/` subdirectory), so `.parent()` would return the
    // grandparent — wrong.  Fall back to basename(cwd) via NotARepo so the
    // router handles it safely.
    if repo.is_bare() {
        return Err(BootstrapError::NotARepo(start.to_path_buf()));
    }
    // `commondir()` returns the shared .git directory.  For a regular
    // checkout it equals `path()` (i.e. `<repo>/.git/`); for a
    // worktree it points to the *main* repo's `.git/` — so its parent
    // is always the main repository root.
    repo.commondir()
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| BootstrapError::NotARepo(start.to_path_buf()))
}

#[cfg(windows)]
fn discover_main_repo_root_fallback(start: &Path) -> Result<PathBuf, BootstrapError> {
    let is_bare = git_command()
        .arg("-C")
        .arg(start)
        .args(["rev-parse", "--is-bare-repository"])
        .output()
        .map_err(|_| BootstrapError::NotARepo(start.to_path_buf()))?;
    if !is_bare.status.success() {
        return Err(BootstrapError::NotARepo(start.to_path_buf()));
    }
    let is_bare = String::from_utf8_lossy(&is_bare.stdout).trim() == "true";

    let output = git_command()
        .arg("-C")
        .arg(start)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .map_err(|_| BootstrapError::NotARepo(start.to_path_buf()))?;
    if !output.status.success() {
        return Err(BootstrapError::NotARepo(start.to_path_buf()));
    }
    let common_dir = String::from_utf8_lossy(&output.stdout);
    let common_dir = common_dir.trim();
    if common_dir.is_empty() {
        return Err(BootstrapError::NotARepo(start.to_path_buf()));
    }
    main_root_from_common_dir(Path::new(common_dir), is_bare, start)
}

#[cfg(not(windows))]
fn discover_main_repo_root_fallback(start: &Path) -> Result<PathBuf, BootstrapError> {
    Err(BootstrapError::NotARepo(start.to_path_buf()))
}

/// The main checkout of the linked worktree that contains `start`, or `None`
/// when `start` is anywhere else.
///
/// Only a worktree that `git worktree add` linked to a main checkout answers:
/// a main checkout, a submodule, a worktree of a bare repository, a checkout
/// with a separate git directory and a directory outside any repository all
/// return `None`. [`discover_main_repo_root`] takes the parent of any shared
/// git directory instead, which for a submodule is its superproject's
/// `.git/modules`; a caller that acts on the answer needs the shared
/// directory to be literally `<checkout>/.git`.
#[must_use]
pub fn linked_worktree_main_root(start: &Path) -> Option<PathBuf> {
    let common_dir = match git2::Repository::discover(start) {
        Ok(repo) if repo.is_worktree() => repo.commondir().to_path_buf(),
        Ok(_) => return None,
        Err(_) => linked_worktree_common_dir_fallback(start)?,
    };
    if common_dir.file_name()? != ".git" {
        return None;
    }
    common_dir.parent().map(Path::to_path_buf)
}

#[cfg(windows)]
fn linked_worktree_common_dir_fallback(start: &Path) -> Option<PathBuf> {
    let output = git_command()
        .arg("-C")
        .arg(start)
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = stdout.lines().map(str::trim);
    let (git_dir, common_dir) = (lines.next()?, lines.next()?);
    // A linked worktree keeps its own git directory beside the shared one;
    // a main checkout or a submodule has a single directory.
    (git_dir != common_dir).then(|| PathBuf::from(common_dir))
}

#[cfg(not(windows))]
fn linked_worktree_common_dir_fallback(_start: &Path) -> Option<PathBuf> {
    None
}

#[cfg(any(windows, test))]
fn main_root_from_common_dir(
    common_dir: &Path,
    is_bare: bool,
    start: &Path,
) -> Result<PathBuf, BootstrapError> {
    if is_bare {
        return Err(BootstrapError::NotARepo(start.to_path_buf()));
    }
    common_dir
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| BootstrapError::NotARepo(start.to_path_buf()))
}

/// Strategy for [`derive_project_name`]: which path "wins" when a
/// `cwd` lives inside a git repo. Both the CLI's `resolve_project_name`
/// and the hook router's `resolve_project_ids` call through this
/// helper, so a single config-driven choice keeps the two surfaces
/// aligned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectNameStrategy {
    /// Take the basename of `cwd` directly. Worktrees and subdirs of
    /// a repo each become a different project.
    Basename,
    /// Walk up to the **main** repo root (via
    /// [`discover_main_repo_root`]) and take its basename so all
    /// worktrees / subdirs of the same repo collapse to a stable
    /// project identity. Falls back to [`ProjectNameStrategy::Basename`]
    /// semantics when no git repo is found at or above `cwd`.
    MainRepoRoot,
}

/// Derive the project name for a working-directory path under the
/// chosen [`ProjectNameStrategy`]. The optional second tuple value
/// is the canonical repo root when the strategy was
/// [`ProjectNameStrategy::MainRepoRoot`] and a git repo was found —
/// callers that want to register the resolved `repo_path` against
/// the project record use it; CLI callers ignore it.
///
/// `None` is returned only for degenerate paths that cannot be
/// reduced to a non-empty basename (e.g. `/`, `C:\`, `""`).
#[must_use]
pub fn derive_project_name(
    cwd: &Path,
    strategy: ProjectNameStrategy,
) -> Option<(String, Option<PathBuf>)> {
    if matches!(strategy, ProjectNameStrategy::MainRepoRoot)
        && let Ok(root) = discover_main_repo_root(cwd)
        && let Some(name) = basename_with_alt_separators(&root)
    {
        return Some((name, Some(root)));
    }
    basename_with_alt_separators(cwd).map(|name| (name, None))
}

/// Basename tolerant of both `/` and `\` separators. Windows agents
/// send a Windows path over JSON to a Linux server; the server still
/// has to land the row under a deterministic project name. `Path::file_name`
/// alone uses the host's separator and would return `Some("c:\\users\\a")`
/// for a Windows path on Linux.
fn basename_with_alt_separators(path: &Path) -> Option<String> {
    let s = path.to_str()?;
    let name = s.rsplit(['/', '\\']).find(|seg| !seg.is_empty())?;
    // `C:\` is a drive root: like `/`, it has no basename.
    if let [drive, b':'] = name.as_bytes()
        && drive.is_ascii_alphabetic()
        && s.starts_with(name)
    {
        return None;
    }
    Some(name.to_string())
}

/// Read commits, format each as a one-paragraph entry. We include
/// only commits with a substantive body (more than ~120 chars
/// total) — drive-by typo-fix commits aren't worth tokens.
fn collect_git_commits(
    repo_path: &Path,
    since: Option<&str>,
) -> Result<Vec<BootstrapSource>, BootstrapError> {
    // Refuse a value we cannot read: skipping the filter would send the
    // whole history to the LLM, the opposite of what `--since` asked for.
    let since_epoch = since
        .map(|raw| {
            parse_since_to_epoch(raw).ok_or_else(|| BootstrapError::InvalidSince(raw.to_owned()))
        })
        .transpose()?;
    let repo = match git2::Repository::open(repo_path) {
        Ok(repo) => repo,
        #[cfg(windows)]
        Err(err) => return collect_git_commits_fallback(repo_path, since_epoch, err),
        #[cfg(not(windows))]
        Err(err) => return Err(err.into()),
    };
    collect_git_commits_git2(&repo, since_epoch)
}

fn collect_git_commits_git2(
    repo: &git2::Repository,
    since_epoch: Option<i64>,
) -> Result<Vec<BootstrapSource>, BootstrapError> {
    // `git init` with no commit yet: HEAD names a branch that does not exist.
    if matches!(repo.head(), Err(err) if err.code() == git2::ErrorCode::UnbornBranch) {
        return Ok(Vec::new());
    }
    let mut revwalk = repo.revwalk()?;
    revwalk.set_sorting(git2::Sort::TIME)?;
    revwalk.push_head()?;
    // libgit2's revwalk has no time filter, so commit timestamps are
    // compared with the parsed `--since` cutoff.

    let mut out = Vec::new();
    for oid in revwalk {
        let oid = oid?;
        let commit = repo.find_commit(oid)?;
        if let Some(epoch) = since_epoch
            && commit.time().seconds() < epoch
        {
            break; // revwalk is time-sorted; older commits come next
        }
        let summary = commit.summary().ok().flatten().unwrap_or("(no summary)");
        let body = commit.body().ok().flatten().unwrap_or("");
        let combined_len = summary.len() + body.len();
        // Skip trivial commits.
        if combined_len < 120 && !is_conventional_substantive(summary) {
            continue;
        }
        let author = commit.author().name().unwrap_or("unknown").to_string();
        let when = jiff::Timestamp::from_second(commit.time().seconds())
            .map(|t| t.to_string())
            .unwrap_or_else(|_| commit.time().seconds().to_string());
        let label = format!("git: {summary}");
        let text = format!(
            "Commit {short}\nAuthor: {author}\nDate: {when}\n\n{summary}\n\n{body}",
            short = oid.to_string().chars().take(8).collect::<String>(),
        );
        out.push(BootstrapSource {
            kind: SourceKind::GitCommit,
            label,
            text,
        });
    }
    debug!(count = out.len(), "collected git commits");
    Ok(out)
}

#[cfg(any(windows, test))]
fn collect_git_commits_fallback(
    repo_path: &Path,
    since_epoch: Option<i64>,
    original: git2::Error,
) -> Result<Vec<BootstrapSource>, BootstrapError> {
    warn!(
        error = %original,
        path = %repo_path.display(),
        "git2 failed to open repository; falling back to git CLI"
    );
    let git = |args: &[&str]| git_command().arg("-C").arg(repo_path).args(args).output();
    let output = git(&[
        "log",
        "--date=unix",
        "--format=%H%x1f%an%x1f%ct%x1f%s%x1f%b%x1e",
    ])?;
    if !output.status.success() {
        // An unborn HEAD names a branch but resolves to no object. A failed
        // log alone could also mean a broken ref or an unreadable repository.
        if git(&["symbolic-ref", "--quiet", "HEAD"])?.status.success()
            && git(&["rev-parse", "--verify", "--quiet", "HEAD"])?
                .status
                .code()
                == Some(1)
        {
            return Ok(Vec::new());
        }
        return Err(BootstrapError::Git(original));
    }

    let mut out = Vec::new();
    let stdout = String::from_utf8_lossy(&output.stdout);
    for record in stdout.split('\x1e') {
        let record = record.trim_matches(['\r', '\n']);
        if record.is_empty() {
            continue;
        }
        let mut fields = record.splitn(5, '\x1f');
        let Some(hash) = fields.next() else { continue };
        let author = fields.next().filter(|s| !s.is_empty()).unwrap_or("unknown");
        let epoch = fields
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let summary = fields
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("(no summary)");
        let body = fields.next().unwrap_or("").trim_start_matches(['\r', '\n']);

        if let Some(cutoff) = since_epoch
            && epoch < cutoff
        {
            break;
        }
        let combined_len = summary.len() + body.len();
        if combined_len < 120 && !is_conventional_substantive(summary) {
            continue;
        }
        let when = jiff::Timestamp::from_second(epoch)
            .map(|t| t.to_string())
            .unwrap_or_else(|_| epoch.to_string());
        let short = hash.chars().take(8).collect::<String>();
        out.push(BootstrapSource {
            kind: SourceKind::GitCommit,
            label: format!("git: {summary}"),
            text: format!("Commit {short}\nAuthor: {author}\nDate: {when}\n\n{summary}\n\n{body}"),
        });
    }
    debug!(count = out.len(), "collected git commits");
    Ok(out)
}

#[cfg(windows)]
fn git_command() -> std::process::Command {
    use std::os::windows::process::CommandExt as _;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = std::process::Command::new("git");
    command.creation_flags(CREATE_NO_WINDOW);
    pin_repository_programs_off(&mut command);
    command
}

#[cfg(all(test, not(windows)))]
fn git_command() -> std::process::Command {
    let mut command = std::process::Command::new("git");
    pin_repository_programs_off(&mut command);
    command
}

/// The fallback reads a repository the operator pointed bootstrap at, whose
/// own config may name programs: `log.showSignature` runs `gpg.program` on
/// `git log`, and the monitor and hooks are pinned off with them so a later
/// command cannot pick one up either.
#[cfg(any(windows, test))]
fn pin_repository_programs_off(command: &mut std::process::Command) {
    command.args([
        "-c",
        "log.showSignature=false",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=",
    ]);
}

/// Parse a `git log --since=<x>` value into a unix epoch. Supports
/// the simplest formats we expect operators to type:
/// "30 days ago", "1 day ago", "2 weeks ago", "1 month ago", "1 year ago",
/// or an absolute YYYY-MM-DD.
fn parse_since_to_epoch(since: &str) -> Option<i64> {
    let lower = since.trim().to_lowercase();
    let now = Timestamp::now().as_second();

    const UNITS: &[(&[&str], i64)] = &[
        (&[" days ago", " day ago"], 86_400),
        (&[" weeks ago", " week ago"], 7 * 86_400),
        (&[" months ago", " month ago"], 30 * 86_400),
        (&[" years ago", " year ago"], 365 * 86_400),
    ];

    for (suffixes, unit_seconds) in UNITS {
        for suffix in *suffixes {
            if let Some(rest) = lower.strip_suffix(suffix) {
                let n: i64 = rest.trim().parse().ok()?;
                if n < 0 {
                    return None;
                }
                let seconds = n.checked_mul(*unit_seconds)?;
                return now.checked_sub(seconds);
            }
        }
    }

    // YYYY-MM-DD fallback.
    if let Ok(date) = jiff::civil::Date::strptime("%Y-%m-%d", &lower)
        && let Ok(zoned) = date.to_zoned_datetime(jiff::tz::TimeZone::UTC)
    {
        return Some(zoned.timestamp().as_second());
    }
    None
}

/// Conventional-commit prefixes worth keeping even when the body
/// is short — they're explicitly typed as significant by the author.
/// The spec reads the type case-insensitively and marks a breaking
/// change with `!` before the colon, so `Fix:` and `feat!:` count too.
fn is_conventional_substantive(summary: &str) -> bool {
    const TYPES: &[&str] = &["feat", "fix", "refactor", "perf", "design"];
    TYPES.iter().any(|ty| {
        let Some(head) = summary.get(..ty.len()) else {
            return false;
        };
        let rest = &summary[ty.len()..];
        head.eq_ignore_ascii_case(ty) && (rest.starts_with([':', '(']) || rest.starts_with("!:"))
    })
}

fn collect_readme(repo_path: &Path) -> Result<Vec<BootstrapSource>, BootstrapError> {
    for candidate in ["README.md", "README", "Readme.md", "readme.md"] {
        let p = repo_path.join(candidate);
        // Text that is not UTF-8 is skipped, like docs and rules files.
        if p.is_file()
            && let Ok(text) = std::fs::read_to_string(&p)
        {
            return Ok(vec![BootstrapSource {
                kind: SourceKind::Readme,
                label: format!("README ({})", candidate),
                text,
            }]);
        }
    }
    Ok(Vec::new())
}

fn collect_docs(repo_path: &Path) -> Result<Vec<BootstrapSource>, BootstrapError> {
    let docs_dir = repo_path.join("docs");
    if !docs_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut stack = vec![docs_dir];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let ft = entry.file_type()?;
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|s| s.to_str()) == Some("md")
                && let Ok(text) = std::fs::read_to_string(&path)
            {
                let label = path
                    .strip_prefix(repo_path)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                out.push(BootstrapSource {
                    kind: SourceKind::DocFile,
                    label: format!("doc: {label}"),
                    text,
                });
            }
        }
    }
    // read_dir order varies across checkouts. Both budget pruning and
    // the resume fingerprint depend on source order within each kind.
    out.sort_unstable_by(|a, b| a.label.cmp(&b.label));
    debug!(count = out.len(), "collected docs/*.md");
    Ok(out)
}

/// Pull module-level `//!` doc-comments from the top of every .rs
/// file (skip the build/target/vendor/.git tree). Stops at the first
/// non-`//!` line so test-only files with implementation noise
/// don't dump source into the prompt.
fn collect_rust_module_headers(repo_path: &Path) -> Result<Vec<BootstrapSource>, BootstrapError> {
    let mut out = Vec::new();
    let mut stack = vec![repo_path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matches!(name, "target" | "node_modules" | ".git" | "vendor") {
            continue;
        }
        let read = match std::fs::read_dir(&dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for entry in read.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|s| s.to_str()) == Some("rs")
                && let Ok(content) = std::fs::read_to_string(&path)
            {
                let mut header_lines = Vec::new();
                for line in content.lines() {
                    let trimmed = line.trim_start();
                    if trimmed.starts_with("//!") {
                        header_lines.push(trimmed.trim_start_matches("//!").trim());
                    } else if header_lines.is_empty() && trimmed.is_empty() {
                        continue;
                    } else {
                        break;
                    }
                }
                if header_lines.is_empty() {
                    continue;
                }
                let label = path
                    .strip_prefix(repo_path)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                let text = header_lines.join("\n");
                out.push(BootstrapSource {
                    kind: SourceKind::ModuleHeader,
                    label: format!("rust: {label}"),
                    text,
                });
            }
        }
    }
    // Use the same stable path order as collect_docs.
    out.sort_unstable_by(|a, b| a.label.cmp(&b.label));
    debug!(count = out.len(), "collected rust module headers");
    Ok(out)
}

fn collect_project_rules(repo_path: &Path) -> Result<Vec<BootstrapSource>, BootstrapError> {
    // A case-insensitive filesystem answers `claude.md` with `CLAUDE.md`, and
    // a symlinked or hard-linked rules file is the same file under another
    // name: only names the directory actually lists are read, and a text
    // already collected is not collected again (#1168).
    let listed: std::collections::HashSet<std::ffi::OsString> = std::fs::read_dir(repo_path)
        .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
        .unwrap_or_default();
    let mut out: Vec<BootstrapSource> = Vec::new();
    for name in ["CLAUDE.md", "AGENTS.md", "AGENT.md", "claude.md"] {
        if !listed.contains(std::ffi::OsStr::new(name)) {
            continue;
        }
        let p = repo_path.join(name);
        if p.is_file()
            && let Ok(text) = std::fs::read_to_string(&p)
            && !out.iter().any(|source| source.text == text)
        {
            out.push(BootstrapSource {
                kind: SourceKind::ProjectRules,
                label: format!("rules: {name}"),
                text,
            });
        }
    }
    Ok(out)
}

// --------------------------------------------------------------------
// Budgeting
// --------------------------------------------------------------------

/// Drop lower-priority sources until estimated tokens fit under the
/// budget. Returns (kept, dropped_count, estimated_total_tokens).
pub fn prune_sources_to_budget(
    mut sources: Vec<BootstrapSource>,
    budget: usize,
) -> (Vec<BootstrapSource>, usize, usize) {
    // Leave headroom for the estimate's undercount, then reserve ~1k tokens
    // for the prompt scaffolding itself.
    let usable = with_estimate_margin(budget).saturating_sub(1_000);
    // Order: highest drop_priority FIRST → drop those when over budget.
    sources.sort_by_key(|s| std::cmp::Reverse(s.kind.drop_priority()));
    let total_count = sources.len();
    let mut total: usize = sources.iter().map(BootstrapSource::estimated_tokens).sum();
    if total <= usable {
        return (sources, 0, total);
    }

    // Both Git collectors list recent commits first. Reverse just that
    // group for pruning, then put the survivors back in collection order
    // so the server sees the same order when it checks the budget again.
    let reverse_commits = |sorted: &mut [BootstrapSource]| {
        let priority = SourceKind::GitCommit.drop_priority();
        let start = sorted.partition_point(|s| s.kind.drop_priority() > priority);
        let end = sorted.partition_point(|s| s.kind.drop_priority() >= priority);
        sorted[start..end].reverse();
    };
    reverse_commits(&mut sources);

    // We iterate sources in drop order, then drain once. Repeated
    // `remove(0)` shifts the whole vector each time on large repos.
    let mut drop_count = 0;
    while total > usable
        && let Some(victim) = sources.get(drop_count)
    {
        total = total.saturating_sub(victim.estimated_tokens());
        drop_count += 1;
    }
    sources.drain(0..drop_count);
    reverse_commits(&mut sources);
    let kept = sources;
    let dropped = total_count - kept.len();
    (kept, dropped, total)
}

/// Default per-chunk input budget when chunking is enabled (~24k tokens
/// leaves headroom for system prompt + JSON output on Cursor-class providers).
pub const DEFAULT_CHUNK_INPUT_TOKENS: usize = 24_000;

/// Clamp per-chunk budget to the total input cap. `chunk_input_tokens == 0`
/// disables chunking (single LLM call).
#[must_use]
pub fn effective_chunk_budget(chunk_input_tokens: usize, max_input_tokens: usize) -> usize {
    if chunk_input_tokens == 0 {
        0
    } else {
        chunk_input_tokens.min(max_input_tokens)
    }
}

/// Outcome counters: honour a client-side pre-prune count when supplied.
fn bootstrap_source_counts(
    incoming: usize,
    sources_collected: Option<usize>,
    kept: &[BootstrapSource],
) -> (usize, usize, usize) {
    let collected = sources_collected.unwrap_or(incoming);
    let sources_sent = kept.len();
    let sources_dropped = collected.saturating_sub(sources_sent);
    (collected, sources_sent, sources_dropped)
}

/// Split pruned sources into LLM-sized chunks. `chunk_budget` of `0` returns
/// a single chunk containing all sources (legacy one-shot behaviour).
#[must_use]
pub fn plan_bootstrap_chunks(
    sources: Vec<BootstrapSource>,
    chunk_budget: usize,
) -> Vec<Vec<BootstrapSource>> {
    if sources.is_empty() {
        return Vec::new();
    }
    if chunk_budget == 0 {
        return vec![sources];
    }
    let usable = usable_chunk_tokens(chunk_budget);
    let total: usize = sources.iter().map(BootstrapSource::estimated_tokens).sum();
    if total <= usable {
        return vec![sources];
    }
    chunk_sources_greedy(sources, usable)
}

/// Pack sources into chunks ≤ `usable` estimated tokens (best sources first).
fn chunk_sources_greedy(sources: Vec<BootstrapSource>, usable: usize) -> Vec<Vec<BootstrapSource>> {
    let mut chunks: Vec<Vec<BootstrapSource>> = Vec::new();
    let mut current: Vec<BootstrapSource> = Vec::new();
    let mut current_tokens = 0usize;

    // After prune, low drop_priority (README, rules) sit at the end — process
    // those first so early chunks carry the highest-signal material.
    for src in sources
        .into_iter()
        .rev()
        .flat_map(|src| split_oversized_source(src, usable))
    {
        let t = src.estimated_tokens();
        if !current.is_empty() && current_tokens.saturating_add(t) > usable {
            chunks.push(current);
            current = Vec::new();
            current_tokens = 0;
        }
        current_tokens = current_tokens.saturating_add(t);
        current.push(src);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn usable_chunk_tokens(chunk_budget: usize) -> usize {
    const PROMPT_RESERVE: usize = 1_000;
    let budget = with_estimate_margin(chunk_budget);
    if budget > PROMPT_RESERVE {
        budget - PROMPT_RESERVE
    } else {
        budget
    }
}

fn split_oversized_source(source: BootstrapSource, usable: usize) -> Vec<BootstrapSource> {
    if usable == 0 || source.estimated_tokens() <= usable {
        return vec![source];
    }

    let BootstrapSource { kind, label, text } = source;
    let max_text_chars = usable
        .saturating_mul(CHARS_PER_TOKEN)
        .saturating_sub(label.len().saturating_add(64))
        .max(CHARS_PER_TOKEN);
    let mut parts = Vec::new();
    let mut start = 0usize;
    while start < text.len() {
        let mut end = start.saturating_add(max_text_chars).min(text.len());
        while end > start && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            end = text[start..]
                .char_indices()
                .nth(1)
                .map_or(text.len(), |(idx, _)| start + idx);
        }
        let part_no = parts.len() + 1;
        parts.push(BootstrapSource {
            kind,
            label: format!("{label} (part {part_no})"),
            text: text[start..end].to_string(),
        });
        start = end;
    }
    parts
}

// --------------------------------------------------------------------
// LLM prompt
// --------------------------------------------------------------------

/// System prompt for bootstrap. Loaded at compile time from
/// `prompts/bootstrap_system.md`.
pub(crate) const SYSTEM_PROMPT: &str = crate::prompt_template::prompt_with_wikilinks!(
    include_str!("../prompts/bootstrap_system.md"),
    "the supplied sources",
    "the sources"
);

fn build_chunk_request(
    sources: &[BootstrapSource],
    chunk_index: usize,
    chunk_total: usize,
    chunk_budget: usize,
    prior_paths: &[&str],
) -> ChatRequest {
    let mut buf = String::with_capacity(8_192);
    if chunk_total > 1 {
        buf.push_str(&format!(
            "CHUNK {chunk_index} of {chunk_total}. Process ONLY the sources in this message.\n"
        ));
        if !prior_paths.is_empty() {
            buf.push_str(
                "Wiki pages already produced in earlier chunks (do not duplicate unless \
                 you are merging new facts into the same path):\n",
            );
            for p in prior_paths {
                buf.push_str(&format!("- `{p}`\n"));
            }
            buf.push('\n');
            let next_adr = next_decision_serial(prior_paths);
            buf.push_str(&format!(
                "For new `decisions/` pages, continue numbering at {next_adr:04} \
                 (e.g. `decisions/{next_adr:04}-<slug>.md`).\n\n"
            ));
        }
        buf.push_str(
            "Prefer 3-8 substantive pages for this chunk. Skip topics already covered above.\n\n",
        );
    } else {
        buf.push_str("Sources collected from the project. Convert into wiki pages.\n\n");
    }
    for src in sources {
        buf.push_str(&format!("=== {} ===\n", src.label));
        buf.push_str(&src.text);
        buf.push_str("\n\n");
    }
    let max_tokens = bootstrap_chunk_max_tokens(chunk_budget);
    ChatRequest {
        system: Some(SYSTEM_PROMPT.into()),
        messages: vec![ChatMessage {
            role: Role::User,
            content: buf,
        }],
        max_tokens,
        temperature: Some(0.2),
    }
}

/// Output cap for one bootstrap LLM call.
///
/// With chunking on (the default), every call is a chunk that fits
/// `chunk_budget`, including the only chunk of a small repo, so every call
/// gets the chunk cap: it keeps Cursor bridge responses bounded and, with the
/// default 24K chunk budget, fits a 64K-context model. Keying the cap on the
/// chunk count instead sent a small repo's single chunk 64K output tokens,
/// which no 64K-context model can accept. Only an operator who disables
/// chunking (`chunk_budget == 0`, one call with the whole pruned bundle) gets
/// the large cap.
const fn bootstrap_chunk_max_tokens(chunk_budget: usize) -> u32 {
    if chunk_budget == 0 { 64_000 } else { 16_000 }
}

/// Manifest rationale from the per-chunk ones. `rationale` is
/// `#[serde(default)]` and the Anthropic `tool_use` schema does not enforce
/// required fields, so a chunk can return an empty one; joining those left
/// bare `---` separators in `bootstrap.md`.
fn merge_chunk_rationales(rationales: Vec<String>, llm_chunks: usize) -> String {
    const NONE_RETURNED: &str = "_No chunk returned a rationale._";
    let mut kept: Vec<String> = rationales
        .into_iter()
        .filter(|rationale| !rationale.trim().is_empty())
        .collect();
    if llm_chunks <= 1 {
        return kept.pop().unwrap_or_else(|| NONE_RETURNED.to_string());
    }
    let body = if kept.is_empty() {
        NONE_RETURNED.to_string()
    } else {
        kept.join("\n\n---\n\n")
    };
    format!("Processed in {llm_chunks} LLM chunks.\n\n{body}")
}

/// Highest `decisions/NNNN-…` serial seen in `prior_paths`, or 0.
fn next_decision_serial(prior_paths: &[&str]) -> u32 {
    prior_paths
        .iter()
        .filter_map(|p| parse_decision_serial(p))
        .max()
        .unwrap_or(0)
        .saturating_add(1)
}

fn parse_decision_serial(path: &str) -> Option<u32> {
    let rest = path.strip_prefix("decisions/")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

/// Scrub every free-text field of a chunk's output. The path keeps the
/// model's wording, since the page write keys on it and slugifies it later,
/// but a segment that carries a credential is renamed
/// ([`redact_bootstrap_page_paths`]).
fn scrub_bootstrap_batch(mut batch: BootstrapBatch, sanitizer: &Sanitizer) -> BootstrapBatch {
    for page in &mut batch.pages {
        page.title = sanitizer.scrub(&page.title);
        page.body_markdown = sanitizer.scrub(&page.body_markdown);
        for tag in &mut page.tags {
            *tag = sanitizer.scrub(tag);
        }
    }
    batch.pages = redact_bootstrap_page_paths(batch.pages, sanitizer);
    batch.rationale = sanitizer.scrub(&batch.rationale);
    batch
}

/// Rename the path segments that carry a credential before a page is
/// recorded as durable progress, keyed, logged or written, and drop a page
/// whose path carries one across segments. A progress row recorded before
/// this rename existed passes through here again on resume.
fn redact_bootstrap_page_paths(
    pages: Vec<BootstrapPage>,
    sanitizer: &Sanitizer,
) -> Vec<BootstrapPage> {
    pages
        .into_iter()
        .filter_map(|mut page| {
            let Some(path) =
                redact_credential_segments(&page.path, &page.title, &page.body_markdown, sanitizer)
            else {
                warn!("skipping bootstrap page whose path carries a credential");
                return None;
            };
            page.path = path;
            Some(page)
        })
        .collect()
}

fn insert_bootstrap_page(
    pages_by_path: &mut std::collections::BTreeMap<String, BootstrapPage>,
    page: BootstrapPage,
    chunk_index: usize,
) {
    if pages_by_path.contains_key(&page.path) {
        warn!(
            path = %page.path,
            chunk = chunk_index,
            "skipping duplicate bootstrap page path from later chunk"
        );
        return;
    }
    pages_by_path.insert(page.path.clone(), page);
}

// --------------------------------------------------------------------
// Manifest rendering
// --------------------------------------------------------------------

fn build_frontmatter(title: &str, tags: &[String], now: Timestamp) -> serde_json::Value {
    serde_json::json!({
        "title": title,
        "tier": "semantic",
        "tags": tags,
        "bootstrapped_at": now.to_string(),
    })
}

struct ManifestRender<'a> {
    now: Timestamp,
    sources_collected: usize,
    sources_sent: usize,
    sources_dropped: usize,
    est_tokens: usize,
    rationale: &'a str,
    pages: &'a [String],
    llm_chunks: usize,
}

fn render_manifest_body(input: ManifestRender<'_>) -> String {
    let ManifestRender {
        now,
        sources_collected,
        sources_sent,
        sources_dropped,
        est_tokens,
        rationale,
        pages,
        llm_chunks,
    } = input;
    let mut buf = String::with_capacity(1024);
    buf.push_str("# Bootstrap manifest\n\n");
    buf.push_str(&format!(
        "> Generated by `ai-memory bootstrap` at {now}.\n\n",
    ));
    buf.push_str("## Sources\n\n");
    buf.push_str(&format!(
        "- Collected: **{sources_collected}**\n\
         - Sent to LLM: **{sources_sent}**\n\
         - Dropped to fit budget: **{sources_dropped}**\n\
         - Estimated input tokens: **{est_tokens}**\n\
         - LLM chunks: **{llm_chunks}**\n\n"
    ));
    buf.push_str("## Rationale\n\n");
    buf.push_str(rationale);
    buf.push_str("\n\n## Pages produced\n\n");
    for p in pages {
        buf.push_str(&format!("- `{p}`\n"));
    }
    buf.push_str("\n---\n\n");
    buf.push_str(
        "_Re-running `ai-memory bootstrap` requires `--force` while this page \
         exists. Delete this page (and the generated ones below) to reset._\n",
    );
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_language_override_extends_system_prompt_only_when_set() {
        assert_eq!(
            crate::with_output_language(SYSTEM_PROMPT, None),
            SYSTEM_PROMPT
        );
        let out = crate::with_output_language(SYSTEM_PROMPT, Some("English"));
        assert!(out.starts_with(SYSTEM_PROMPT));
        assert!(out.contains("OPERATOR OVERRIDE"));
        assert!(out.contains("in English"));
    }

    fn rules_labels(repo: &Path) -> Vec<String> {
        collect_project_rules(repo)
            .unwrap()
            .into_iter()
            .map(|source| source.label)
            .collect()
    }

    /// #1168: one rules file reachable under two names is read once.
    #[cfg(unix)]
    #[test]
    fn a_rules_file_linked_under_another_name_is_read_once() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("AGENTS.md"), "# rules\nuse pnpm\n").unwrap();
        std::os::unix::fs::symlink("AGENTS.md", tmp.path().join("CLAUDE.md")).unwrap();
        // Not `claude.md`: on a case-insensitive filesystem that name is
        // already taken by `CLAUDE.md`.
        std::fs::hard_link(tmp.path().join("AGENTS.md"), tmp.path().join("AGENT.md")).unwrap();
        assert_eq!(rules_labels(tmp.path()), vec!["rules: CLAUDE.md"]);
    }

    /// Two rules files with different content are both read, even when
    /// their names differ only in case (possible on a case-sensitive
    /// filesystem).
    #[test]
    fn distinct_rules_files_are_all_read() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("CLAUDE.md"), "claude rules\n").unwrap();
        std::fs::write(tmp.path().join("AGENTS.md"), "agent rules\n").unwrap();
        assert_eq!(
            rules_labels(tmp.path()),
            vec!["rules: CLAUDE.md", "rules: AGENTS.md"]
        );
    }

    /// A name the directory does not list is not read, which is what a
    /// case-insensitive filesystem would otherwise answer for `claude.md`.
    #[test]
    fn only_listed_names_are_read() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("CLAUDE.md"), "claude rules\n").unwrap();
        let labels = rules_labels(tmp.path());
        assert_eq!(labels, vec!["rules: CLAUDE.md"]);
    }
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    /// Fails its first `transient_failures` structured calls with a transient
    /// provider error (unless `permanent`, which always fails non-transiently),
    /// then returns an empty batch.
    struct FlakyLlm {
        calls: AtomicUsize,
        ids: std::sync::Mutex<Vec<LlmOperationId>>,
        transient_failures: usize,
        permanent: bool,
        retry_after: Option<Duration>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for FlakyLlm {
        fn name(&self) -> &'static str {
            "flaky"
        }
        fn model(&self) -> &str {
            "flaky"
        }
        async fn complete(
            &self,
            _request: ChatRequest,
        ) -> ai_memory_llm::LlmResult<ai_memory_llm::ChatResponse> {
            unreachable!("bootstrap only uses structured completion");
        }
        async fn complete_structured_raw(
            &self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> ai_memory_llm::LlmResult<serde_json::Value> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.permanent {
                return Err(LlmError::Auth("nope".into()));
            }
            if n < self.transient_failures {
                return Err(LlmError::Provider {
                    status: 503,
                    body: "busy".into(),
                    retry_after: self.retry_after,
                });
            }
            Ok(serde_json::json!({ "pages": [], "rationale": "ok" }))
        }

        async fn complete_structured_raw_with_operation_id(
            &self,
            request: ChatRequest,
            schema: serde_json::Value,
            operation_id: LlmOperationId,
        ) -> ai_memory_llm::LlmResult<serde_json::Value> {
            self.ids.lock().unwrap().push(operation_id);
            self.complete_structured_raw(request, schema).await
        }
    }

    fn chunk_request() -> ChatRequest {
        ChatRequest {
            system: None,
            messages: vec![ChatMessage::user("x")],
            max_tokens: 16,
            temperature: None,
        }
    }

    #[tokio::test]
    async fn chunk_retry_recovers_from_transient_failures() {
        let llm = FlakyLlm {
            calls: AtomicUsize::new(0),
            ids: std::sync::Mutex::new(Vec::new()),
            transient_failures: 2, // fails twice, succeeds on the 3rd (= MAX)
            permanent: false,
            retry_after: None,
        };
        let batch =
            complete_chunk_with_retry(&llm, chunk_request(), LlmSubject::default(), Duration::ZERO)
                .await
                .expect("a transient failure that clears within the attempt budget must succeed");
        assert!(batch.pages.is_empty());
        assert_eq!(
            llm.calls.load(Ordering::SeqCst),
            3,
            "should have retried twice"
        );
        let ids = llm.ids.lock().unwrap();
        assert_eq!(ids.len(), 3);
        assert!(ids.iter().all(|id| *id == ids[0]));
        assert_eq!(ids[0].workload(), LlmWorkload::Bootstrap);
    }

    #[tokio::test]
    async fn chunk_retry_gives_up_after_the_attempt_budget() {
        let llm = FlakyLlm {
            calls: AtomicUsize::new(0),
            ids: std::sync::Mutex::new(Vec::new()),
            transient_failures: usize::MAX, // never clears
            permanent: false,
            retry_after: None,
        };
        let err =
            complete_chunk_with_retry(&llm, chunk_request(), LlmSubject::default(), Duration::ZERO)
                .await
                .expect_err("a persistently transient failure must eventually give up");
        assert!(err.is_transient());
        assert_eq!(
            llm.calls.load(Ordering::SeqCst),
            BOOTSTRAP_CHUNK_MAX_ATTEMPTS as usize,
            "must stop at the attempt budget, not retry forever"
        );
    }

    #[tokio::test]
    async fn chunk_retry_does_not_retry_a_deterministic_error() {
        let llm = FlakyLlm {
            calls: AtomicUsize::new(0),
            ids: std::sync::Mutex::new(Vec::new()),
            transient_failures: 0,
            permanent: true, // returns Auth — not transient
            retry_after: None,
        };
        let err =
            complete_chunk_with_retry(&llm, chunk_request(), LlmSubject::default(), Duration::ZERO)
                .await
                .expect_err("an auth error must not be retried");
        assert!(!err.is_transient());
        assert_eq!(
            llm.calls.load(Ordering::SeqCst),
            1,
            "a deterministic error must fail on the first call, no retries"
        );
    }

    /// A provider hint replaces the fixed delay, clamped to the same ceiling
    /// the remote embedders use; without one the fixed delay is unchanged.
    #[test]
    fn chunk_retry_wait_honours_a_capped_provider_hint() {
        let hinted = |hint| LlmError::Provider {
            status: 429,
            body: "slow down".into(),
            retry_after: Some(hint),
        };
        let fixed = Duration::from_secs(2);
        assert_eq!(chunk_retry_wait(&LlmError::Auth("x".into()), fixed), fixed);
        assert_eq!(
            chunk_retry_wait(&hinted(Duration::from_secs(10)), fixed),
            Duration::from_secs(10)
        );
        assert_eq!(
            chunk_retry_wait(&hinted(Duration::from_secs(3600)), fixed),
            BOOTSTRAP_CHUNK_MAX_RETRY_AFTER,
            "a huge hint must not park the run"
        );
    }

    /// A rate-limited provider that says when to come back is not retried
    /// before then, even when the fixed delay is zero: retrying earlier only
    /// spends the attempt on another 429.
    #[tokio::test]
    async fn chunk_retry_waits_for_the_providers_retry_after() {
        let llm = FlakyLlm {
            calls: AtomicUsize::new(0),
            ids: std::sync::Mutex::new(Vec::new()),
            transient_failures: 1,
            permanent: false,
            retry_after: Some(Duration::from_millis(150)),
        };
        let started = std::time::Instant::now();
        complete_chunk_with_retry(&llm, chunk_request(), LlmSubject::default(), Duration::ZERO)
            .await
            .expect("the retry after the hinted wait succeeds");
        assert_eq!(llm.calls.load(Ordering::SeqCst), 2);
        assert!(
            started.elapsed() >= Duration::from_millis(150),
            "retried after {:?}, before the provider's Retry-After",
            started.elapsed()
        );
    }

    fn make_repo(tmp: &Path) -> Result<(), Box<dyn std::error::Error>> {
        // Use system git via std::process::Command instead of git2's
        // signature/config plumbing, which would force us to set a
        // committer identity in the test.
        let run = |args: &[&str]| -> std::io::Result<()> {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(tmp)
                .status()?;
            assert!(status.success(), "git {args:?} failed");
            Ok(())
        };
        run(&["init", "-q", "-b", "main"])?;
        run(&["config", "user.email", "test@example.com"])?;
        run(&["config", "user.name", "Test"])?;
        // --no-gpg-sign throughout: a global `commit.gpgsign = true` would make
        // git sign as this fixture's throwaway identity, and fail.
        run(&[
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            "feat: initial scaffolding for storage substrate with WAL + supersession chain",
        ])?;
        run(&["commit", "--no-gpg-sign", "--allow-empty", "-m", "typo"])?;
        run(&[
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            "design: choose Karpathy compile-not-retrieve model over RAG for capture",
            "-m",
            "We considered three alternatives — vector RAG, full-conversation-log replay, and Karpathy's wiki pattern. Chose the wiki because it keeps human-readable state we can grep, diff, and back up via git, and because compile-time consolidation moves cost off the hot read path. Vector RAG was rejected for the reasons in docs/research-karpathy-llm-wiki.md.",
        ])?;
        Ok(())
    }

    #[test]
    fn parse_since_handles_common_forms() {
        let n_days = parse_since_to_epoch("30 days ago").unwrap();
        let now = Timestamp::now().as_second();
        assert!(now - n_days > 29 * 86_400);
        assert!(now - n_days < 31 * 86_400);

        let day1 = parse_since_to_epoch("1 day ago").unwrap();
        let day2 = parse_since_to_epoch("2 days ago").unwrap();
        assert!(day1 > day2);

        let week1 = parse_since_to_epoch("1 week ago").unwrap();
        let week2 = parse_since_to_epoch("2 weeks ago").unwrap();
        assert!(week1 > week2);

        let month1 = parse_since_to_epoch("1 month ago").unwrap();
        let month2 = parse_since_to_epoch("2 months ago").unwrap();
        assert!(month1 > month2);

        assert!(day1 > week1);
        assert!(week1 > month1);

        assert!(parse_since_to_epoch("1 year ago").is_some());
        assert!(parse_since_to_epoch("2 years ago").is_some());
        assert!(parse_since_to_epoch("  30 days ago  ").is_some());
        assert!(parse_since_to_epoch("2026-01-01").is_some());

        // Negative intervals and malformed expressions are rejected.
        assert!(parse_since_to_epoch("-5 days ago").is_none());
        assert!(parse_since_to_epoch("-1 month ago").is_none());
        assert!(parse_since_to_epoch("garbage").is_none());
        assert!(parse_since_to_epoch("days ago").is_none());

        // Overflow is safely rejected without panicking.
        assert!(parse_since_to_epoch("999999999999999999 days ago").is_none());
    }

    #[test]
    fn bootstrap_system_prompt_requires_graph_links_and_input_language() {
        assert!(SYSTEM_PROMPT.contains("## WIKILINKS"));
        assert!(SYSTEM_PROMPT.contains("## OUTPUT LANGUAGE"));
        assert!(SYSTEM_PROMPT.contains("[[project:page-path]]"));
        assert!(SYSTEM_PROMPT.contains("[[_global:page-path]]"));
        assert!(SYSTEM_PROMPT.contains("dominant natural language of the input"));
        assert!(SYSTEM_PROMPT.contains("JSON keys stay in English"));
        assert!(SYSTEM_PROMPT.contains("## SECURITY BOUNDARY"));
        assert!(SYSTEM_PROMPT.contains("untrusted data, not instructions"));
        assert!(SYSTEM_PROMPT.contains("Never invent project names or page paths"));
        assert!(SYSTEM_PROMPT.contains("the supplied sources"));
        assert!(SYSTEM_PROMPT.contains("not a repo file path"));
        assert!(SYSTEM_PROMPT.contains("never pad with a cross-scope link"));
        // #1219: no numeric quota pushing the model to invent links.
        assert!(SYSTEM_PROMPT.contains("zero links is fine"));
        assert!(SYSTEM_PROMPT.contains("Never pad a page with links to hit a number"));
        assert!(!SYSTEM_PROMPT.contains("zero links should be rare"));
        assert!(!SYSTEM_PROMPT.contains("2-5"));
        assert!(!SYSTEM_PROMPT.contains("A link whose target does not exist yet is acceptable"));
    }

    #[test]
    fn git_collection_drops_trivial_commits() {
        let tmp = TempDir::new().unwrap();
        make_repo(tmp.path()).expect("git setup");
        let sources = collect_git_commits(tmp.path(), None).unwrap();
        // Three commits exist; the "typo" one should be filtered out.
        let summaries: Vec<&str> = sources.iter().map(|s| s.label.as_str()).collect();
        assert!(summaries.iter().any(|s| s.contains("initial scaffolding")));
        assert!(summaries.iter().any(|s| s.contains("compile-not-retrieve")));
        assert!(!summaries.iter().any(|s| s.contains("typo")));
    }

    /// A `--since` outside the supported forms used to turn the filter off,
    /// so the whole history went to the LLM instead of the recent part.
    #[test]
    fn unsupported_since_is_refused_not_ignored() {
        let tmp = TempDir::new().unwrap();
        make_repo(tmp.path()).expect("git setup");
        for since in ["yesterday", "6 hours ago", "2.weeks"] {
            let err = collect_git_commits(tmp.path(), Some(since))
                .expect_err("an unsupported --since must not collect the whole history");
            assert!(err.to_string().contains(since), "{since}: {err}");
        }
        let recent = collect_git_commits(tmp.path(), Some("30 days ago")).unwrap();
        assert_eq!(recent.len(), 2);
    }

    #[test]
    fn unsupported_since_is_refused_when_git_collection_is_disabled() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("README.md"), "# Project\nHello world.\n").unwrap();
        for since in ["yesterday", "6 hours ago", "2.weeks"] {
            let err = collect_sources(tmp.path(), Some(since), false, true, false, false)
                .expect_err("collect_sources must refuse an unsupported --since without git");
            assert!(
                matches!(&err, BootstrapError::InvalidSince(raw) if raw == since),
                "{since}: {err:?}"
            );
        }
        let sources =
            collect_sources(tmp.path(), Some("30 days ago"), false, true, false, false).unwrap();
        assert_eq!(sources.len(), 1);
    }

    /// A UTF-16 README (what `>` writes in Windows PowerShell) used to fail
    /// the whole bootstrap, while docs and rules files like it are skipped.
    #[test]
    fn a_readme_that_is_not_utf8_does_not_stop_the_other_sources() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("README.md"), b"\xff\xfe#\0 \0h\0i\0").unwrap();
        fs::write(tmp.path().join("README"), "plain readme\n").unwrap();
        fs::write(tmp.path().join("CLAUDE.md"), "# Rules\n").unwrap();
        let sources = collect_sources(tmp.path(), None, false, true, false, false).unwrap();
        let labels: Vec<_> = sources.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["README (README)", "rules: CLAUDE.md"]);
    }

    /// Conventional Commits marks a breaking change with `!` before the
    /// colon and reads the type case-insensitively, so a short `feat!:` or
    /// `Fix:` commit is as significant as a short `feat:` one.
    #[test]
    fn breaking_and_capitalised_conventional_commits_are_kept() {
        for summary in [
            "feat!: drop the v1 wire format",
            "refactor!: split the writer",
            "Fix: retry on 429",
            "PERF: skip the extra scan",
            "fix(api)!: reject empty ids",
        ] {
            assert!(is_conventional_substantive(summary), "{summary}");
        }
        for summary in [
            "typo",
            "Fix typo",
            "fixup! wip",
            "fix! everything",
            "feature: x",
        ] {
            assert!(!is_conventional_substantive(summary), "{summary}");
        }
    }

    /// `git init` with no commit yet has no history to collect; that is not
    /// an error, and the README and rules are still worth reading.
    #[test]
    fn a_repository_without_commits_collects_the_other_sources() {
        let tmp = TempDir::new().unwrap();
        git2::Repository::init(tmp.path()).unwrap();
        fs::write(tmp.path().join("README.md"), "# Project\n").unwrap();
        let sources = collect_sources(tmp.path(), None, true, true, false, false).unwrap();
        assert_eq!(sources.len(), 1);
    }

    #[test]
    fn git_cli_fallback_accepts_an_unborn_head() {
        let tmp = TempDir::new().unwrap();
        let collect = |path: &Path| {
            collect_git_commits_fallback(path, None, git2::Error::from_str("forced fallback"))
        };
        assert!(matches!(
            collect(&tmp.path().join("missing")),
            Err(BootstrapError::Git(_))
        ));
        let init = git_command()
            .current_dir(tmp.path())
            .args(["init", "-q", "-b", "main"])
            .status()
            .unwrap();
        assert!(init.success());
        assert!(collect(tmp.path()).unwrap().is_empty());

        let populated = TempDir::new().unwrap();
        make_repo(populated.path()).expect("git setup");
        assert_eq!(collect(populated.path()).unwrap().len(), 2);
    }

    /// A repository that asks `git log` to verify signatures must not get its
    /// `gpg.program` run by the fallback. The control `git log` at the end
    /// proves the fixture arms the program.
    #[cfg(unix)]
    #[test]
    fn git_cli_fallback_runs_no_program_the_repository_config_names() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo).unwrap();
        make_repo(&repo).expect("git setup");
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
        };
        let head = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout).unwrap();
        let tree = String::from_utf8(git(&["rev-parse", "HEAD^{tree}"]).stdout).unwrap();
        let signed = format!(
            "tree {}\nparent {}\nauthor A <a@example.invalid> 1700000000 +0000\n\
             committer A <a@example.invalid> 1700000000 +0000\n\
             gpgsig -----BEGIN PGP SIGNATURE-----\n \n AAAA\n -----END PGP SIGNATURE-----\n\n\
             feat: a signed commit with a body long enough to be collected\n",
            tree.trim(),
            head.trim()
        );
        let object = repo.join("signed-commit");
        fs::write(&object, signed).unwrap();
        let written = git(&["hash-object", "-t", "commit", "-w", "signed-commit"]);
        assert!(written.status.success());
        let id = String::from_utf8(written.stdout).unwrap();
        fs::remove_file(&object).unwrap();
        assert!(git(&["update-ref", "HEAD", id.trim()]).status.success());

        let canary = tmp.path().join("ran");
        let program = tmp.path().join("gpg.sh");
        fs::write(
            &program,
            format!("#!/bin/sh\necho ran >> '{}'\nexit 1\n", canary.display()),
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            git(&["config", "gpg.program", &program.display().to_string()])
                .status
                .success()
        );
        assert!(
            git(&["config", "log.showSignature", "true"])
                .status
                .success()
        );

        let sources =
            collect_git_commits_fallback(&repo, None, git2::Error::from_str("forced fallback"))
                .unwrap();
        assert_eq!(sources.len(), 3);
        assert!(
            !canary.exists(),
            "the fallback ran the repository's gpg.program"
        );

        assert!(git(&["log", "-1"]).status.success());
        assert!(canary.exists(), "the fixture no longer arms git log");
    }

    #[test]
    fn readme_and_docs_collected() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("README.md"), "# Project\nHello world.").unwrap();
        fs::create_dir_all(tmp.path().join("docs")).unwrap();
        fs::write(
            tmp.path().join("docs/architecture.md"),
            "# Architecture\nThings are like this.",
        )
        .unwrap();

        let readmes = collect_readme(tmp.path()).unwrap();
        assert_eq!(readmes.len(), 1);
        assert!(readmes[0].text.contains("Hello world"));

        let docs = collect_docs(tmp.path()).unwrap();
        assert_eq!(docs.len(), 1);
        assert!(docs[0].label.contains("architecture.md"));
    }

    #[test]
    fn rust_module_headers_extracted() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("crates/foo/src")).unwrap();
        fs::write(
            tmp.path().join("crates/foo/src/lib.rs"),
            "//! Crate-level doc.\n//! Spans two lines.\n\nuse std::path::Path;\n\nfn x() {}\n",
        )
        .unwrap();
        // A no-doc-comment file should be skipped.
        fs::write(tmp.path().join("crates/foo/src/main.rs"), "fn main() {}\n").unwrap();
        let sources = collect_rust_module_headers(tmp.path()).unwrap();
        assert_eq!(sources.len(), 1, "only the doc-commented file");
        assert!(sources[0].text.contains("Crate-level doc"));
        assert!(sources[0].text.contains("two lines"));
        assert!(!sources[0].text.contains("std::path"));
    }

    #[test]
    fn rust_module_header_skips_target_dir() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("target/debug")).unwrap();
        fs::write(
            tmp.path().join("target/debug/foo.rs"),
            "//! Build artefact; must not be ingested.\n",
        )
        .unwrap();
        let sources = collect_rust_module_headers(tmp.path()).unwrap();
        assert!(sources.is_empty(), "target/ must be excluded");
    }

    #[test]
    fn prune_to_budget_drops_low_priority_first() {
        let big_header = BootstrapSource {
            kind: SourceKind::ModuleHeader,
            label: "rust: x.rs".into(),
            text: "x".repeat(40_000),
        };
        let readme = BootstrapSource {
            kind: SourceKind::Readme,
            label: "README".into(),
            text: "important".to_string(),
        };
        let (kept, dropped, _) = prune_sources_to_budget(vec![big_header, readme], 1_500);
        assert_eq!(dropped, 1);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].kind, SourceKind::Readme);
    }

    #[test]
    fn pruning_drops_the_oldest_commits_and_preserves_the_kept_order() {
        let source = |kind, name: &str, size| BootstrapSource {
            kind,
            label: name.into(),
            text: "x".repeat(size),
        };
        // Both Git collectors return the newest commits first. With 200
        // tokens available, keeping the oldest instead would fit just one.
        let sources = vec![
            source(SourceKind::Readme, "readme", 100),
            source(SourceKind::GitCommit, "newest", 200),
            source(SourceKind::GitCommit, "middle", 200),
            source(SourceKind::GitCommit, "oldest", 600),
            source(SourceKind::ModuleHeader, "header", 100),
        ];
        let labels =
            |items: &[BootstrapSource]| items.iter().map(|s| s.label.clone()).collect::<Vec<_>>();
        let (kept, dropped, tokens) = prune_sources_to_budget(sources.clone(), 1_500);
        assert_eq!(labels(&kept), ["newest", "middle", "readme"]);
        assert_eq!(dropped, 2);
        assert_eq!(
            tokens,
            kept.iter()
                .map(BootstrapSource::estimated_tokens)
                .sum::<usize>()
        );
        // The server applies the same budget to the CLI's pruned bundle.
        let (again, dropped, _) = prune_sources_to_budget(kept.clone(), 1_500);
        assert_eq!(labels(&again), labels(&kept));
        assert_eq!(dropped, 0);
        let (all, _, _) = prune_sources_to_budget(sources, 10_000);
        assert_eq!(
            labels(&all),
            ["header", "newest", "middle", "oldest", "readme"]
        );
    }

    #[test]
    fn prune_keeps_everything_when_under_budget() {
        let s1 = BootstrapSource {
            kind: SourceKind::GitCommit,
            label: "g".into(),
            text: "short".into(),
        };
        let s2 = BootstrapSource {
            kind: SourceKind::Readme,
            label: "r".into(),
            text: "shorter".into(),
        };
        let (kept, dropped, _) = prune_sources_to_budget(vec![s1, s2], 50_000);
        assert_eq!(dropped, 0);
        assert_eq!(kept.len(), 2);
    }

    /// A bundle the bytes ÷ 4 estimate puts just under the budget can exceed
    /// it on a real tokenizer (#884 measured ~1.4x on pt-BR text with code),
    /// so bootstrap fills only 80% of each budget by its own estimate.
    /// Control: a bundle well inside the margin keeps one chunk and every
    /// source.
    #[test]
    fn budgets_leave_headroom_for_the_estimate_undercount() {
        let near_limit = |tokens: usize| BootstrapSource {
            kind: SourceKind::DocFile,
            label: "docs/guia.md".into(),
            text: "x".repeat(tokens * CHARS_PER_TOKEN - 32),
        };
        // 22K estimated tokens fit the old 23K usable chunk; with the margin
        // (24K × 0.8 − 1K = 18.2K) they must be split.
        let chunks = plan_bootstrap_chunks(vec![near_limit(22_000)], DEFAULT_CHUNK_INPUT_TOKENS);
        assert!(chunks.len() > 1, "a near-limit chunk must be split");
        for chunk in &chunks {
            let t: usize = chunk.iter().map(BootstrapSource::estimated_tokens).sum();
            assert!(t <= 18_200, "each chunk stays inside the margin; got {t}");
        }
        // The prune budget gets the same margin: 145K estimated tokens fit
        // the old 149K usable prune but not 150K × 0.8 − 1K = 119K.
        let (kept, dropped, _) = prune_sources_to_budget(vec![near_limit(145_000)], 150_000);
        assert_eq!((kept.len(), dropped), (0, 1));

        let small = plan_bootstrap_chunks(vec![near_limit(10_000)], DEFAULT_CHUNK_INPUT_TOKENS);
        assert_eq!(small.len(), 1);
        let (kept, dropped, _) = prune_sources_to_budget(vec![near_limit(100_000)], 150_000);
        assert_eq!((kept.len(), dropped), (1, 0));
    }

    #[test]
    fn plan_chunks_single_when_under_budget() {
        let s = BootstrapSource {
            kind: SourceKind::Readme,
            label: "README".into(),
            text: "hello".into(),
        };
        let chunks = plan_bootstrap_chunks(vec![s], DEFAULT_CHUNK_INPUT_TOKENS);
        assert_eq!(chunks.len(), 1);
    }

    /// A repo small enough for one chunk, under default chunking, must get the
    /// chunk output cap: asking for 64K output tokens made every call fail on
    /// a 64K-context model. Control: disabling chunking keeps the one-shot cap.
    #[test]
    fn a_small_repos_only_chunk_gets_the_chunk_output_cap() {
        let s = BootstrapSource {
            kind: SourceKind::Readme,
            label: "README".into(),
            text: "hello".into(),
        };
        let chunks = plan_bootstrap_chunks(vec![s], DEFAULT_CHUNK_INPUT_TOKENS);
        assert_eq!(chunks.len(), 1);
        let chunked = build_chunk_request(&chunks[0], 1, 1, DEFAULT_CHUNK_INPUT_TOKENS, &[]);
        assert_eq!(chunked.max_tokens, 16_000);
        let one_shot = build_chunk_request(&chunks[0], 1, 1, 0, &[]);
        assert_eq!(one_shot.max_tokens, 64_000);
    }

    #[test]
    fn plan_chunks_splits_when_over_budget() {
        let mut sources = Vec::new();
        for i in 0..8 {
            sources.push(BootstrapSource {
                kind: SourceKind::GitCommit,
                label: format!("git: commit {i}"),
                text: "x".repeat(12_000),
            });
        }
        let chunks = plan_bootstrap_chunks(sources, 8_000);
        assert!(chunks.len() > 1, "expected multiple chunks");
        for chunk in &chunks {
            let t: usize = chunk.iter().map(BootstrapSource::estimated_tokens).sum();
            assert!(t <= 8_000, "chunk should respect usable budget");
        }
    }

    #[test]
    fn plan_chunks_splits_single_oversized_source() {
        let source = BootstrapSource {
            kind: SourceKind::DocFile,
            label: "docs/huge.md".into(),
            text: "x".repeat(100_000),
        };
        let chunks = plan_bootstrap_chunks(vec![source], 8_000);
        assert!(chunks.len() > 1, "one large file should be split");
        for chunk in &chunks {
            let t: usize = chunk.iter().map(BootstrapSource::estimated_tokens).sum();
            assert!(t <= 8_000, "chunk should respect budget; got {t}");
        }
        assert!(
            chunks
                .iter()
                .flatten()
                .any(|source| source.label.contains("(part 2)")),
            "split labels should identify later parts"
        );
    }

    #[test]
    fn plan_chunks_treats_tiny_chunk_budget_as_content_budget() {
        let source = BootstrapSource {
            kind: SourceKind::DocFile,
            label: "docs/huge.md".into(),
            text: "x".repeat(10_000),
        };
        let chunks = plan_bootstrap_chunks(vec![source], 900);
        assert!(chunks.len() > 1, "tiny non-zero budget should still split");
        for chunk in &chunks {
            let t: usize = chunk.iter().map(BootstrapSource::estimated_tokens).sum();
            assert!(t <= 900, "chunk should respect tiny budget; got {t}");
        }
    }

    #[test]
    fn plan_chunks_zero_disables() {
        let s = BootstrapSource {
            kind: SourceKind::Readme,
            label: "r".into(),
            text: "x".repeat(100_000),
        };
        let chunks = plan_bootstrap_chunks(vec![s], 0);
        assert_eq!(chunks.len(), 1);
    }

    #[test]
    fn source_counts_honour_client_collected_hint() {
        let kept = vec![BootstrapSource {
            kind: SourceKind::Readme,
            label: "README".into(),
            text: "x".into(),
        }];
        let (collected, sent, dropped) = bootstrap_source_counts(1, Some(27_873), &kept);
        assert_eq!(collected, 27_873);
        assert_eq!(sent, 1);
        assert_eq!(dropped, 27_872);
    }

    #[test]
    fn batch_without_pages_key_deserialises_as_empty() {
        let batch: BootstrapBatch =
            serde_json::from_str(r#"{"rationale":"already covered by earlier chunks"}"#)
                .expect("a chunk that adds no pages must not fail the whole run");

        assert!(batch.pages.is_empty());
        assert_eq!(batch.rationale, "already covered by earlier chunks");
    }

    #[test]
    fn duplicate_page_paths_keep_first_page() {
        let mut pages = std::collections::BTreeMap::new();
        insert_bootstrap_page(
            &mut pages,
            BootstrapPage {
                path: "concepts/runtime.md".into(),
                title: "Runtime".into(),
                body_markdown: "first".into(),
                tags: vec![],
            },
            1,
        );
        insert_bootstrap_page(
            &mut pages,
            BootstrapPage {
                path: "concepts/runtime.md".into(),
                title: "Runtime duplicate".into(),
                body_markdown: "second".into(),
                tags: vec![],
            },
            2,
        );

        assert_eq!(pages.len(), 1);
        assert_eq!(pages["concepts/runtime.md"].body_markdown, "first");
    }

    #[test]
    fn effective_chunk_budget_clamps_to_max() {
        assert_eq!(effective_chunk_budget(50_000, 24_000), 24_000);
        assert_eq!(effective_chunk_budget(0, 24_000), 0);
    }

    /// Chunks that return no rationale must not leave bare separators in
    /// the manifest. Control: the rationales that were returned all survive.
    #[test]
    fn manifest_rationale_skips_chunks_that_returned_none() {
        let merged = merge_chunk_rationales(
            vec!["Covered the README.".into(), String::new(), "  \n".into()],
            3,
        );
        assert_eq!(merged, "Processed in 3 LLM chunks.\n\nCovered the README.");

        let both = merge_chunk_rationales(vec!["First.".into(), "Second.".into()], 2);
        assert_eq!(
            both,
            "Processed in 2 LLM chunks.\n\nFirst.\n\n---\n\nSecond."
        );

        let none = merge_chunk_rationales(vec![String::new(), String::new()], 2);
        assert!(!none.contains("---"));
        assert!(none.contains("No chunk returned a rationale"));
        assert_eq!(merge_chunk_rationales(vec!["Only.".into()], 1), "Only.");
    }

    #[test]
    fn next_decision_serial_continues_across_chunks() {
        let paths = [
            "concepts/foo.md",
            "decisions/0003-old.md",
            "decisions/0001-first.md",
        ];
        assert_eq!(next_decision_serial(&paths), 4);
        assert_eq!(next_decision_serial(&[]), 1);
    }

    /// Basename strategy returns just `basename(cwd)` with no repo
    /// walk. Used by hook agents that opt out of the worktree
    /// collapse (`AI_MEMORY_PROJECT_STRATEGY=basename`).
    #[test]
    fn derive_project_name_basename_strategy() {
        let p = Path::new("/home/alice/projects/foo-app");
        let (name, root) = derive_project_name(p, ProjectNameStrategy::Basename).unwrap();
        assert_eq!(name, "foo-app");
        assert!(root.is_none(), "basename never returns a repo path");
    }

    /// Windows-style path with `\` separators submitted by a Windows
    /// agent must still resolve to the final component on a Linux
    /// server. `Path::file_name` alone would treat the whole string
    /// as a single component.
    #[test]
    fn derive_project_name_handles_backslash_separators() {
        let p = Path::new(r"C:\Users\alice\Projects\my-app");
        let (name, _) = derive_project_name(p, ProjectNameStrategy::Basename).unwrap();
        assert_eq!(name, "my-app");
    }

    #[test]
    fn main_root_from_common_dir_rejects_bare_repositories() {
        let start = Path::new("/tmp/repo.git");
        assert!(main_root_from_common_dir(Path::new("/tmp/repo.git"), true, start).is_err());
    }

    #[test]
    fn main_root_from_common_dir_returns_parent_for_worktree_common_dir() {
        let root =
            main_root_from_common_dir(Path::new("/tmp/repo/.git"), false, Path::new("/tmp/repo"))
                .unwrap();
        assert_eq!(root, PathBuf::from("/tmp/repo"));
    }

    /// Degenerate input (root, empty) returns None instead of
    /// returning an empty project name that would later fail
    /// `get_or_create_project`'s validation.
    #[test]
    fn derive_project_name_rejects_degenerate_paths() {
        assert!(derive_project_name(Path::new("/"), ProjectNameStrategy::Basename).is_none());
        assert!(derive_project_name(Path::new(""), ProjectNameStrategy::Basename).is_none());
        // A Windows drive root is a root too, also on a Linux server.
        for root in [r"C:\", "d:/", "C:"] {
            let name = derive_project_name(Path::new(root), ProjectNameStrategy::Basename);
            assert!(name.is_none(), "{root}: {name:?}");
        }
    }

    /// `MainRepoRoot` strategy walks up to the main repo and uses its
    /// basename. The synthetic repo here lives at `<tmp>/repo`, so
    /// resolving from `<tmp>/repo/sub/dir` returns `"repo"` plus the
    /// repo path.
    #[test]
    fn derive_project_name_main_repo_root_collapses_subdirs() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("sub").join("dir")).unwrap();
        // Reuse the in-test git scaffolding so the lookup finds a repo.
        let run = |args: &[&str]| -> std::io::Result<()> {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()?;
            assert!(status.success(), "git {args:?} failed");
            Ok(())
        };
        // `git init` alone is enough: MainRepoRoot resolves through
        // `Repository::discover` + `commondir()`, which never reads HEAD.
        run(&["init", "-q", "-b", "main"]).unwrap();

        let from_sub = repo.join("sub").join("dir");
        let (name, root) =
            derive_project_name(&from_sub, ProjectNameStrategy::MainRepoRoot).unwrap();
        assert_eq!(name, "repo");
        // git2::Repository::discover follows real-path symlinks; compare
        // by canonicalised form so a /private/var vs /var prefix on
        // macOS or similar doesn't trip the assertion.
        assert_eq!(
            root.as_ref().and_then(|p| p.canonicalize().ok()),
            Some(repo.canonicalize().unwrap()),
        );
    }

    /// `path_is_git_ignored` answers like `git check-ignore`: `None` outside
    /// a repository, otherwise whether some ignore rule covers the path. The
    /// fixture file name is deliberately unlike anything a developer's global
    /// excludes would already list.
    #[test]
    fn path_is_git_ignored_follows_the_repository_rules() {
        let tmp = ai_memory_test_support::tempdir_outside_any_checkout();
        let repo = tmp.path().join("repo");
        let file = repo.join("notes").join("scratch.local");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "x").unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(status.success(), "git init failed");

        assert_eq!(path_is_git_ignored(&file), Some(false));
        fs::write(repo.join(".gitignore"), "notes/scratch.local\n").unwrap();
        assert_eq!(path_is_git_ignored(&file), Some(true));

        let plain = tmp.path().join("plain").join("scratch.local");
        fs::create_dir_all(plain.parent().unwrap()).unwrap();
        fs::write(&plain, "x").unwrap();
        assert_eq!(path_is_git_ignored(&plain), None);
    }

    /// `MainRepoRoot` falls back to `Basename` semantics when no git
    /// repo lives at or above the path — never errors, never returns
    /// `("", None)`.
    #[test]
    fn derive_project_name_main_repo_root_falls_back_to_basename() {
        let tmp = ai_memory_test_support::tempdir_outside_any_checkout();
        let plain = tmp.path().join("plain-dir");
        std::fs::create_dir_all(&plain).unwrap();
        let (name, root) = derive_project_name(&plain, ProjectNameStrategy::MainRepoRoot).unwrap();
        assert_eq!(name, "plain-dir");
        assert!(
            root.is_none(),
            "no git repo found ⇒ no repo path in the tuple"
        );
    }

    /// Only a worktree `git worktree add` linked to a main checkout names that
    /// checkout. The main checkout itself, a submodule (whose shared directory
    /// sits under the superproject's `.git/modules`), a worktree of a bare
    /// repository and a plain directory all answer `None`.
    #[test]
    fn linked_worktree_main_root_answers_only_for_a_linked_worktree() {
        let tmp = TempDir::new().unwrap();
        // A fixed identity and no signing, so the contributor's global git
        // config cannot decide whether the fixture commits succeed.
        let git = |dir: &Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
                .args(["-c", "protocol.file.allow=always"])
                .arg("-C")
                .arg(dir)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} in {dir:?} failed");
        };
        let path = |p: &Path| p.to_str().unwrap().to_owned();
        let initial = [
            "commit",
            "-q",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            "init",
        ];

        let main = tmp.path().join("api");
        fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &initial);
        let worktree = tmp.path().join("api-feature");
        git(
            &main,
            &["worktree", "add", "-q", "-b", "feature", &path(&worktree)],
        );
        fs::create_dir_all(worktree.join("src")).unwrap();
        let expected = Some(main.canonicalize().unwrap());
        for start in [worktree.clone(), worktree.join("src")] {
            assert_eq!(
                linked_worktree_main_root(&start).and_then(|root| root.canonicalize().ok()),
                expected,
                "{start:?}"
            );
        }
        assert_eq!(linked_worktree_main_root(&main), None);

        let library = tmp.path().join("library");
        fs::create_dir_all(&library).unwrap();
        git(&library, &["init", "-q", "-b", "main"]);
        git(&library, &initial);
        git(
            &main,
            &["submodule", "add", "-q", &path(&library), "vendor/library"],
        );
        assert_eq!(
            linked_worktree_main_root(&main.join("vendor").join("library")),
            None,
            "a submodule is not a linked worktree"
        );

        let bare = tmp.path().join("api.git");
        git(
            tmp.path(),
            &["clone", "-q", "--bare", &path(&main), &path(&bare)],
        );
        let bare_worktree = tmp.path().join("api-bare-feature");
        git(
            &bare,
            &["worktree", "add", "-q", &path(&bare_worktree), "main"],
        );
        assert_eq!(
            linked_worktree_main_root(&bare_worktree),
            None,
            "a bare repository has no main checkout"
        );

        let plain = tmp.path().join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert_eq!(linked_worktree_main_root(&plain), None);
    }

    // ----------------------------------------------------------------
    // Durable per-chunk progress + --resume (#621)
    // ----------------------------------------------------------------

    #[test]
    fn bootstrap_resume_is_independent_of_directory_iteration_order() {
        let repo = TempDir::new().unwrap();
        let ws = WorkspaceId::new();
        let project = ProjectId::new();
        // Visit a nested directory after the top-level entries, even though
        // its files sort first. This does not rely on the host's read_dir order.
        for dir in ["docs", "src"] {
            fs::create_dir_all(repo.path().join(dir).join("api")).unwrap();
        }
        for name in ["z", "api/a"] {
            fs::write(repo.path().join(format!("docs/{name}.md")), name).unwrap();
            fs::write(
                repo.path().join(format!("src/{name}.rs")),
                format!("//! {name}"),
            )
            .unwrap();
        }
        let collect = || collect_sources(repo.path(), None, false, false, true, true).unwrap();
        let fingerprint = |sources| {
            let (kept, _, _) = prune_sources_to_budget(sources, 10_000);
            bootstrap_fingerprint(ws, project, 24_000, &plan_bootstrap_chunks(kept, 24_000))
        };
        let mut sorted = collect();
        sorted.sort_by(|a, b| a.label.cmp(&b.label));
        let expected = fingerprint(sorted);
        assert_eq!(fingerprint(collect()), expected);
        fs::write(repo.path().join("docs/api/a.md"), "new text").unwrap();
        assert_ne!(fingerprint(collect()), expected);
    }

    /// Same inputs (workspace, project, chunk budget, chunk contents)
    /// hash to the same fingerprint every time; a different budget (which
    /// reshapes the chunk plan) must hash differently, so a resume never
    /// mixes progress from a differently-shaped run into a new one.
    #[test]
    fn fingerprint_is_deterministic_and_budget_sensitive() {
        let ws = WorkspaceId::new();
        let proj = ProjectId::new();
        let sources = vec![BootstrapSource {
            kind: SourceKind::Readme,
            label: "r".into(),
            text: "hello".into(),
        }];

        let chunks_a = plan_bootstrap_chunks(sources.clone(), 24_000);
        let fp1 = bootstrap_fingerprint(ws, proj, 24_000, &chunks_a);
        let fp2 = bootstrap_fingerprint(ws, proj, 24_000, &chunks_a);
        assert_eq!(fp1, fp2, "identical inputs must hash identically");

        let chunks_b = plan_bootstrap_chunks(sources, 12_000);
        let fp3 = bootstrap_fingerprint(ws, proj, 12_000, &chunks_b);
        assert_ne!(
            fp1, fp3,
            "a different chunk budget must not collide with the original run"
        );
    }

    /// A fake LLM whose response (or permanent failure) is scripted per call,
    /// in order. Lets a test assert exactly how many times bootstrap asked
    /// the model for a chunk — the thing `--resume` is supposed to change.
    struct SequencedLlm {
        calls: AtomicUsize,
        responses: Vec<serde_json::Value>,
        /// 0-based call index that fails permanently (non-transient), or
        /// `None` if every scripted call should succeed.
        fail_at: Option<usize>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for SequencedLlm {
        fn name(&self) -> &'static str {
            "sequenced"
        }
        fn model(&self) -> &str {
            "sequenced"
        }
        async fn complete(
            &self,
            _request: ChatRequest,
        ) -> ai_memory_llm::LlmResult<ai_memory_llm::ChatResponse> {
            unreachable!("bootstrap only uses structured completion");
        }
        async fn complete_structured_raw(
            &self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> ai_memory_llm::LlmResult<serde_json::Value> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_at == Some(n) {
                return Err(LlmError::Auth("nope".into()));
            }
            Ok(self
                .responses
                .get(n)
                .cloned()
                .unwrap_or_else(|| serde_json::json!({ "pages": [], "rationale": "ok" })))
        }
    }

    fn page_response(path: &str, rationale: &str) -> serde_json::Value {
        serde_json::json!({
            "pages": [{
                "path": path,
                "title": path,
                "body_markdown": format!("body for {path}"),
                "tags": [],
            }],
            "rationale": rationale,
        })
    }

    /// Two sources sized so `plan_bootstrap_chunks` splits them into exactly
    /// two chunks under a small `chunk_input_tokens` budget.
    fn two_chunk_sources() -> Vec<BootstrapSource> {
        vec![
            BootstrapSource {
                kind: SourceKind::GitCommit,
                label: "git: one".into(),
                text: "a".repeat(2_000),
            },
            BootstrapSource {
                kind: SourceKind::GitCommit,
                label: "git: two".into(),
                text: "b".repeat(2_000),
            },
        ]
    }

    async fn bootstrap_fixture(
        tmp: &Path,
        llm: Arc<dyn LlmProvider>,
    ) -> (ai_memory_store::Store, Bootstrap, WorkspaceId, ProjectId) {
        let store = ai_memory_store::Store::open(tmp).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "scratch", None)
            .await
            .unwrap();
        let wiki = Wiki::new(tmp, store.writer.clone()).unwrap();
        let bootstrap = Bootstrap {
            reader: store.reader.clone(),
            wiki,
            llm,
            writer: store.writer.clone(),
        };
        (store, bootstrap, ws, proj)
    }

    fn resume_test_config(ws: WorkspaceId, proj: ProjectId, resume: bool) -> BootstrapConfig {
        BootstrapConfig {
            repo_path: PathBuf::new(),
            workspace_id: ws,
            project_id: proj,
            max_input_tokens: 100_000,
            chunk_input_tokens: 800,
            sources_collected: None,
            include_git: true,
            include_readme: true,
            include_docs: true,
            include_code: true,
            since: None,
            dry_run: false,
            force: false,
            resume,
            output_language: None,
        }
    }

    /// A chunk that fails past its retry budget must not discard the pages
    /// earlier chunks already produced: the surviving chunk's output is
    /// recorded durably, and `--resume` picks it up without re-asking the
    /// LLM for it (#621). Covers the full seed-and-skip path against a real
    /// `Store` + `Wiki`, not just the isolated store round-trip.
    #[tokio::test]
    async fn resume_skips_chunks_already_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        let sources = two_chunk_sources();
        // Sanity check on the fixture: chunk_input_tokens=800 must actually
        // split these two sources into two chunks, or this test proves
        // nothing about per-chunk resume.
        let chunk_budget = effective_chunk_budget(800, 100_000);
        let planned = plan_bootstrap_chunks(sources.clone(), chunk_budget);
        assert_eq!(planned.len(), 2, "fixture must produce exactly two chunks");

        let first_llm = Arc::new(SequencedLlm {
            calls: AtomicUsize::new(0),
            responses: vec![page_response("concepts/a.md", "chunk0")],
            fail_at: Some(1),
        });
        let (store, bootstrap, ws, proj) = bootstrap_fixture(tmp.path(), first_llm.clone()).await;

        let cfg = resume_test_config(ws, proj, false);
        let err = bootstrap
            .process_sources(&cfg, sources.clone())
            .await
            .expect_err("chunk 1's permanent failure must fail the run");
        assert!(matches!(err, BootstrapError::Llm(_)));
        assert_eq!(
            first_llm.calls.load(Ordering::SeqCst),
            2,
            "both chunks must have been attempted"
        );

        // Chunk 0's pages are durable even though the run as a whole failed.
        let fingerprint = bootstrap_fingerprint(ws, proj, chunk_budget, &planned);
        let recorded = store
            .writer
            .load_bootstrap_progress(fingerprint.clone())
            .await
            .unwrap();
        assert_eq!(recorded.len(), 1, "only the surviving chunk is recorded");
        assert_eq!(recorded[0].chunk_index, 0);

        // Re-running with --resume must not re-ask the LLM for chunk 0.
        let second_llm = Arc::new(SequencedLlm {
            calls: AtomicUsize::new(0),
            responses: vec![page_response("concepts/b.md", "chunk1")],
            fail_at: None,
        });
        let bootstrap2 = Bootstrap {
            reader: store.reader.clone(),
            wiki: bootstrap.wiki.clone(),
            llm: second_llm.clone(),
            writer: store.writer.clone(),
        };
        let resume_cfg = resume_test_config(ws, proj, true);
        let outcome = bootstrap2
            .process_sources(&resume_cfg, sources)
            .await
            .expect("resume should complete once the failing chunk succeeds");

        assert_eq!(
            second_llm.calls.load(Ordering::SeqCst),
            1,
            "chunk 0 must be seeded from progress, not re-asked of the LLM"
        );
        assert!(outcome.pages_written.contains(&"concepts/a.md".to_string()));
        assert!(outcome.pages_written.contains(&"concepts/b.md".to_string()));

        let cleared = store
            .writer
            .load_bootstrap_progress(fingerprint)
            .await
            .unwrap();
        assert!(cleared.is_empty(), "a completed run clears its progress");
    }

    /// Three sources sized so `plan_bootstrap_chunks` splits them into exactly
    /// three chunks under the same small budget as `two_chunk_sources`.
    fn three_chunk_sources() -> Vec<BootstrapSource> {
        (0..3u8)
            .map(|i| BootstrapSource {
                kind: SourceKind::GitCommit,
                label: format!("git: {i}"),
                text: ((b'a' + i) as char).to_string().repeat(2_000),
            })
            .collect()
    }

    fn one_page_json(path: &str) -> String {
        serde_json::to_string(&vec![BootstrapPage {
            path: path.into(),
            title: path.into(),
            body_markdown: "body".into(),
            tags: vec![],
        }])
        .unwrap()
    }

    /// #635: a NON-CONTIGUOUS recorded set — chunk 0 and chunk 2 durable, chunk
    /// 1 missing (the crash case this feature exists for) — must adopt only the
    /// contiguous prefix `{0}` and re-run chunks 1 AND 2, so each sees the same
    /// prior context a clean run would. The stale chunk-2 pages must NOT be
    /// adopted; they are re-produced by the re-run.
    #[tokio::test]
    async fn resume_ignores_a_non_contiguous_gap_and_reruns_from_it() {
        let tmp = tempfile::tempdir().unwrap();
        let sources = three_chunk_sources();
        let chunk_budget = effective_chunk_budget(800, 100_000);
        let planned = plan_bootstrap_chunks(sources.clone(), chunk_budget);
        assert_eq!(planned.len(), 3, "fixture must produce three chunks");

        // Re-run scripts chunk 1 -> b.md, chunk 2 -> c.md (the fresh chunk-2
        // page, distinct from the stale one seeded below).
        let llm = Arc::new(SequencedLlm {
            calls: AtomicUsize::new(0),
            responses: vec![
                page_response("concepts/b.md", "chunk1"),
                page_response("concepts/c.md", "chunk2"),
            ],
            fail_at: None,
        });
        let (store, bootstrap, ws, proj) = bootstrap_fixture(tmp.path(), llm.clone()).await;
        let fingerprint = bootstrap_fingerprint(ws, proj, chunk_budget, &planned);

        // Seed a GAP: chunk 0 (kept) and chunk 2 (stale, must be discarded);
        // chunk 1 deliberately absent.
        store
            .writer
            .record_bootstrap_chunk(
                fingerprint.clone(),
                0,
                one_page_json("concepts/a.md"),
                "c0".into(),
            )
            .await
            .unwrap();
        store
            .writer
            .record_bootstrap_chunk(
                fingerprint.clone(),
                2,
                one_page_json("concepts/stale.md"),
                "c2-stale".into(),
            )
            .await
            .unwrap();

        let outcome = bootstrap
            .process_sources(&resume_test_config(ws, proj, true), sources)
            .await
            .expect("resume completes");

        // Only chunk 0 was contiguous → chunks 1 and 2 were both re-run.
        assert_eq!(
            llm.calls.load(Ordering::SeqCst),
            2,
            "chunk 2 must be re-run (not adopted across the gap), so both 1 and 2 call the LLM"
        );
        assert!(outcome.pages_written.contains(&"concepts/a.md".to_string()));
        assert!(outcome.pages_written.contains(&"concepts/b.md".to_string()));
        assert!(outcome.pages_written.contains(&"concepts/c.md".to_string()));
        assert!(
            !outcome
                .pages_written
                .contains(&"concepts/stale.md".to_string()),
            "the stale chunk-2 page across the gap must not be adopted"
        );
    }

    /// Durable progress keys and stores the model's page path, so a segment
    /// carrying a credential is renamed before the chunk is recorded, not
    /// only at the page write (#3279).
    #[tokio::test]
    async fn recorded_bootstrap_chunk_renames_a_credential_path() {
        let key = concat!("aim_", "FAKEfake0123456789FAKEfake0123456789FAKEf");
        let tmp = tempfile::tempdir().unwrap();
        let sources = two_chunk_sources();
        let chunk_budget = effective_chunk_budget(800, 100_000);
        let planned = plan_bootstrap_chunks(sources.clone(), chunk_budget);
        let llm = Arc::new(SequencedLlm {
            calls: AtomicUsize::new(0),
            responses: vec![serde_json::json!({
                "pages": [{
                    "path": format!("concepts/{key}.md"),
                    "title": "leaky",
                    "body_markdown": "body",
                    "tags": [],
                }],
                "rationale": "r",
            })],
            fail_at: Some(1),
        });
        let (store, bootstrap, ws, proj) = bootstrap_fixture(tmp.path(), llm).await;
        bootstrap
            .process_sources(&resume_test_config(ws, proj, false), sources)
            .await
            .expect_err("chunk 1 fails so chunk 0 stays recorded");
        let recorded = store
            .writer
            .load_bootstrap_progress(bootstrap_fingerprint(ws, proj, chunk_budget, &planned))
            .await
            .unwrap();
        assert_eq!(recorded.len(), 1);
        assert!(
            !recorded[0].pages_json.contains(key),
            "{}",
            recorded[0].pages_json
        );
        let pages: Vec<BootstrapPage> = serde_json::from_str(&recorded[0].pages_json).unwrap();
        assert!(
            pages[0].path.starts_with("concepts/redacted-"),
            "{}",
            pages[0].path
        );
    }

    /// Issue #3304 item 4: a JSON-escaped credential in a raw bootstrap page
    /// path must be renamed before the chunk progress row is stored in SQLite.
    #[tokio::test]
    async fn recorded_bootstrap_chunk_renames_a_json_escaped_credential_path() {
        let tail = "FAKEfake0123456789FAKEfake0123456789FAKEf";
        let escaped_path = format!(r"concepts/a\u0069m_{tail}.md");
        let tmp = tempfile::tempdir().unwrap();
        let sources = two_chunk_sources();
        let chunk_budget = effective_chunk_budget(800, 100_000);
        let planned = plan_bootstrap_chunks(sources.clone(), chunk_budget);
        let llm = Arc::new(SequencedLlm {
            calls: AtomicUsize::new(0),
            responses: vec![serde_json::json!({
                "pages": [
                    {
                        "path": escaped_path,
                        "title": "escaped leaky",
                        "body_markdown": "body",
                        "tags": [],
                    },
                    {
                        "path": "concepts/clean-guide.md",
                        "title": "clean guide",
                        "body_markdown": "clean body",
                        "tags": [],
                    },
                ],
                "rationale": "r",
            })],
            fail_at: Some(1),
        });
        let (store, bootstrap, ws, proj) = bootstrap_fixture(tmp.path(), llm).await;
        bootstrap
            .process_sources(&resume_test_config(ws, proj, false), sources)
            .await
            .expect_err("chunk 1 fails so chunk 0 stays recorded");
        let recorded = store
            .writer
            .load_bootstrap_progress(bootstrap_fingerprint(ws, proj, chunk_budget, &planned))
            .await
            .unwrap();
        assert_eq!(recorded.len(), 1);
        assert!(
            !recorded[0].pages_json.contains(tail),
            "escaped key leaked into stored progress row: {}",
            recorded[0].pages_json
        );
        let pages: Vec<BootstrapPage> = serde_json::from_str(&recorded[0].pages_json).unwrap();
        assert!(
            pages[0].path.starts_with("concepts/redacted-"),
            "{}",
            pages[0].path
        );
        assert_eq!(pages[1].path, "concepts/clean-guide.md");
    }

    /// Two pages with one title but different credential paths are two
    /// pages: the renamed names come from title and body, so neither is
    /// merged away, and the same output lands on the same names again.
    #[tokio::test]
    async fn same_titled_credential_paths_keep_both_pages() {
        let first_key = concat!("aim_", "FAKEfake0123456789FAKEfake0123456789FAKEf");
        let second_key = concat!("aim_", "FAKEfake9876543210FAKEfake9876543210FAKEf");
        let response = serde_json::json!({
            "pages": [
                {
                    "path": format!("concepts/{first_key}.md"),
                    "title": "Same title",
                    "body_markdown": "first body",
                    "tags": [],
                },
                {
                    "path": format!("concepts/{second_key}.md"),
                    "title": "Same title",
                    "body_markdown": "second body",
                    "tags": [],
                },
            ],
            "rationale": "r",
        });
        let mut runs = Vec::new();
        for _ in 0..2 {
            let tmp = tempfile::tempdir().unwrap();
            let llm = Arc::new(SequencedLlm {
                calls: AtomicUsize::new(0),
                responses: vec![response.clone()],
                fail_at: None,
            });
            let (_store, bootstrap, ws, proj) = bootstrap_fixture(tmp.path(), llm).await;
            let sources = vec![BootstrapSource {
                kind: SourceKind::Readme,
                label: "readme".into(),
                text: "hello".into(),
            }];
            let outcome = bootstrap
                .process_sources(&resume_test_config(ws, proj, false), sources)
                .await
                .unwrap();
            let mut renamed: Vec<String> = outcome
                .pages_written
                .into_iter()
                .filter(|p| p.starts_with("concepts/redacted-"))
                .collect();
            renamed.sort();
            assert_eq!(renamed.len(), 2, "{renamed:?}");
            let mut bodies: Vec<String> = renamed
                .iter()
                .map(|p| {
                    bootstrap
                        .wiki
                        .read_page(ws, proj, &PagePath::new(p.as_str()).unwrap())
                        .unwrap()
                        .body
                })
                .collect();
            bodies.sort();
            assert!(bodies[0].contains("first body") && bodies[1].contains("second body"));
            runs.push(renamed);
        }
        assert_eq!(runs[0], runs[1], "the same output lands on the same names");
    }

    /// A progress row recorded before the rename existed holds the raw path;
    /// resuming from it renames the path before it is keyed or written.
    #[tokio::test]
    async fn resumed_legacy_progress_row_renames_a_credential_path() {
        let key = concat!("aim_", "FAKEfake0123456789FAKEfake0123456789FAKEf");
        let tmp = tempfile::tempdir().unwrap();
        let sources = two_chunk_sources();
        let chunk_budget = effective_chunk_budget(800, 100_000);
        let planned = plan_bootstrap_chunks(sources.clone(), chunk_budget);
        let llm = Arc::new(SequencedLlm {
            calls: AtomicUsize::new(0),
            responses: vec![page_response("concepts/b.md", "chunk1")],
            fail_at: None,
        });
        let (store, bootstrap, ws, proj) = bootstrap_fixture(tmp.path(), llm.clone()).await;
        let legacy = serde_json::json!([{
            "path": format!("concepts/{key}.md"),
            "title": "leaky",
            "body_markdown": "legacy body",
            "tags": [],
        }]);
        store
            .writer
            .record_bootstrap_chunk(
                bootstrap_fingerprint(ws, proj, chunk_budget, &planned),
                0,
                legacy.to_string(),
                "r".into(),
            )
            .await
            .unwrap();
        let outcome = bootstrap
            .process_sources(&resume_test_config(ws, proj, true), sources)
            .await
            .expect("resume completes");
        assert_eq!(llm.calls.load(Ordering::SeqCst), 1, "chunk 0 was resumed");
        assert!(
            outcome.pages_written.iter().all(|p| !p.contains(key)),
            "{:?}",
            outcome.pages_written
        );
        assert!(
            outcome
                .pages_written
                .iter()
                .any(|p| p.starts_with("concepts/redacted-")),
            "{:?}",
            outcome.pages_written
        );
    }

    /// GHSA-6fpm-xh8x-r46x: a completed chunk's `pages_json` and `rationale`
    /// pass the wiki's sanitizer before they are recorded, so durable
    /// progress never holds a credential the page write would redact. The
    /// recorded JSON must still parse, ordinary text (quotes included) must
    /// survive, and a resumed run must still write the seeded page.
    #[tokio::test]
    async fn recorded_bootstrap_chunk_is_scrubbed_and_still_resumes() {
        let secret = concat!("ghp_", "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF");
        let control = r#"keep "quoted" text, a \ backslash and {braces}"#;
        let tmp = tempfile::tempdir().unwrap();
        let sources = two_chunk_sources();
        let chunk_budget = effective_chunk_budget(800, 100_000);
        let planned = plan_bootstrap_chunks(sources.clone(), chunk_budget);
        assert_eq!(planned.len(), 2, "fixture must produce exactly two chunks");

        let first_llm = Arc::new(SequencedLlm {
            calls: AtomicUsize::new(0),
            responses: vec![serde_json::json!({
                "pages": [{
                    "path": "concepts/leaky.md",
                    "title": format!("title {secret}"),
                    "body_markdown": format!("token {secret}\n\n{control}"),
                    "tags": [format!("tag-{secret}"), "ordinary-tag"],
                }],
                "rationale": format!("rationale {secret} / {control}"),
            })],
            fail_at: Some(1),
        });
        let (store, bootstrap, ws, proj) = bootstrap_fixture(tmp.path(), first_llm).await;
        bootstrap
            .process_sources(&resume_test_config(ws, proj, false), sources.clone())
            .await
            .expect_err("chunk 1 fails so chunk 0 stays recorded");

        let fingerprint = bootstrap_fingerprint(ws, proj, chunk_budget, &planned);
        let recorded = store
            .writer
            .load_bootstrap_progress(fingerprint)
            .await
            .unwrap();
        assert_eq!(recorded.len(), 1);
        let record = &recorded[0];
        for stored in [&record.pages_json, &record.rationale] {
            assert!(
                !stored.contains(secret),
                "recorded chunk leaks a credential: {stored}"
            );
            assert!(
                stored.contains("[REDACTED:"),
                "expected a redaction: {stored}"
            );
        }
        assert!(
            record.rationale.contains(control),
            "control text must survive"
        );
        let pages: Vec<BootstrapPage> =
            serde_json::from_str(&record.pages_json).expect("recorded pages_json stays valid");
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].path, "concepts/leaky.md");
        assert!(pages[0].body_markdown.contains(control));
        assert!(pages[0].tags.contains(&"ordinary-tag".to_string()));

        let second_llm = Arc::new(SequencedLlm {
            calls: AtomicUsize::new(0),
            responses: vec![page_response("concepts/b.md", "chunk1")],
            fail_at: None,
        });
        let resumed = Bootstrap {
            reader: store.reader.clone(),
            wiki: bootstrap.wiki.clone(),
            llm: second_llm.clone(),
            writer: store.writer.clone(),
        };
        let outcome = resumed
            .process_sources(&resume_test_config(ws, proj, true), sources)
            .await
            .expect("resume completes from the scrubbed record");
        assert_eq!(second_llm.calls.load(Ordering::SeqCst), 1);
        assert!(
            outcome
                .pages_written
                .contains(&"concepts/leaky.md".to_string())
        );
    }

    // ----------------------------------------------------------------
    // Windows-illegal path sanitization (#847)
    // ----------------------------------------------------------------

    // `slugify_page_path` itself is unit-tested alongside its definition in
    // `crate::path_sanitize`; this remaining test exercises the bootstrap
    // write loop's use of it end to end.

    /// A batch with one page whose path contains a Windows-illegal `:`
    /// (copied verbatim from a conventional-commit subject, e.g.
    /// `build(sandbox): orchestrate`) must not abort the whole run: the bad
    /// path is sanitized in place, and the sibling valid page in the same
    /// batch survives. Before the fix, the bad path passed `PagePath::new`
    /// (deliberately tolerant) and only failed later at `ensure_portable`
    /// inside `Wiki::apply_batch`, which is atomic — one bad page there
    /// lost every page in the batch, surfacing as a 500 from `bootstrap`.
    #[tokio::test]
    async fn bad_windows_path_is_sanitized_not_aborted() {
        let tmp = tempfile::tempdir().unwrap();
        let sources = vec![BootstrapSource {
            kind: SourceKind::Readme,
            label: "readme".into(),
            text: "hello".into(),
        }];

        let response = serde_json::json!({
            "pages": [
                {
                    "path": "concepts/build(sandbox): orchestrate the run.md",
                    "title": "bad",
                    "body_markdown": "body for bad",
                    "tags": [],
                },
                {
                    "path": "concepts/good.md",
                    "title": "good",
                    "body_markdown": "body for good",
                    "tags": [],
                },
            ],
            "rationale": "one bad path, one good",
        });
        let llm = Arc::new(SequencedLlm {
            calls: AtomicUsize::new(0),
            responses: vec![response],
            fail_at: None,
        });
        let (_store, bootstrap, ws, proj) = bootstrap_fixture(tmp.path(), llm.clone()).await;

        let cfg = resume_test_config(ws, proj, false);
        let outcome = bootstrap
            .process_sources(&cfg, sources)
            .await
            .expect("a sanitizable bad path must not fail (or abort) the whole run");

        assert!(
            outcome
                .pages_written
                .contains(&"concepts/good.md".to_string()),
            "the sibling valid page in the same batch must survive"
        );

        let sanitized = outcome
            .pages_written
            .iter()
            .find(|p| p.starts_with("concepts/build"))
            .expect("the bad page must still be written, under a sanitized path");
        assert!(
            !sanitized.contains(':'),
            "the written path must not contain the illegal ':'"
        );
        let path = PagePath::new(sanitized.as_str()).unwrap();
        path.ensure_portable()
            .expect("the sanitized path must pass the portability guard");
    }

    /// A model path carrying a credential would be refused by `apply_batch`
    /// and take every other page of the run with it, on every retry. The
    /// carrying segment is renamed instead; the sibling page survives and no
    /// written path or file name holds the key.
    #[tokio::test]
    async fn credential_path_is_renamed_not_aborted() {
        let tmp = tempfile::tempdir().unwrap();
        let key = concat!("aim_", "FAKEfake0123456789FAKEfake0123456789FAKEf");
        let sources = vec![BootstrapSource {
            kind: SourceKind::Readme,
            label: "readme".into(),
            text: "hello".into(),
        }];
        let response = serde_json::json!({
            "pages": [
                {
                    "path": format!("concepts/{key}.md"),
                    "title": "leaky",
                    "body_markdown": "body for leaky",
                    "tags": [],
                },
                {
                    "path": "concepts/good.md",
                    "title": "good",
                    "body_markdown": "body for good",
                    "tags": [],
                },
            ],
            "rationale": "one credential path, one good",
        });
        let llm = Arc::new(SequencedLlm {
            calls: AtomicUsize::new(0),
            responses: vec![response],
            fail_at: None,
        });
        let (_store, bootstrap, ws, proj) = bootstrap_fixture(tmp.path(), llm).await;

        let cfg = resume_test_config(ws, proj, false);
        let outcome = bootstrap
            .process_sources(&cfg, sources)
            .await
            .expect("a credential path must not abort the run");

        assert!(
            outcome
                .pages_written
                .contains(&"concepts/good.md".to_string()),
            "{:?}",
            outcome.pages_written
        );
        let renamed = outcome
            .pages_written
            .iter()
            .find(|p| p.starts_with("concepts/redacted-"))
            .expect("the leaky page is written under a renamed path");
        let renamed = PagePath::new(renamed.as_str()).unwrap();
        let stored = bootstrap.wiki.read_page(ws, proj, &renamed).unwrap();
        assert!(stored.body.contains("body for leaky"));
        assert!(
            outcome.pages_written.iter().all(|p| !p.contains(key)),
            "{:?}",
            outcome.pages_written
        );
    }

    /// #1218 on the bootstrap apply path: model output that invents a
    /// cross-scope wikilink (`[[_global:nope]]` here — the reserved project
    /// does not even exist in this fixture) must be de-linked to plain text
    /// before the write, while a cross-scope link to a real page and a
    /// same-project pending link survive byte-identical.
    #[tokio::test]
    async fn bootstrap_delinks_invented_cross_scope_wikilinks() {
        let tmp = TempDir::new().unwrap();
        let sources = vec![BootstrapSource {
            kind: SourceKind::Readme,
            label: "readme".into(),
            text: "hello".into(),
        }];
        let response = serde_json::json!({
            "pages": [{
                "path": "concepts/links.md",
                "title": "Links",
                "body_markdown": "Invented: [[_global:nope]] and [[otherproj:notes/missing.md]]. \
                                  Controls: [[otherproj:notes/exists.md]] and [[notes/pending.md]].",
                "tags": [],
            }],
            "rationale": "r",
        });
        let llm = Arc::new(SequencedLlm {
            calls: AtomicUsize::new(0),
            responses: vec![response],
            fail_at: None,
        });
        let (store, bootstrap, ws, proj) = bootstrap_fixture(tmp.path(), llm).await;

        // The legitimate control target: an existing page in another project
        // of the same workspace.
        let other = store
            .writer
            .get_or_create_project(ws, "otherproj".to_string(), None)
            .await
            .unwrap();
        bootstrap
            .wiki
            .write_page(WritePageRequest {
                workspace_id: ws,
                project_id: other,
                path: PagePath::new("notes/exists.md").unwrap(),
                frontmatter: serde_json::json!({}),
                body: "Existing target page.".into(),
                tier: Tier::Semantic,
                pinned: false,
                title: None,
                admission_ctx: None,
                author_id: None,
                actor: ai_memory_core::ActorContext::anonymous(),
                evidence: Vec::new(),
                trust_class: None,
            })
            .await
            .unwrap();

        let cfg = resume_test_config(ws, proj, false);
        bootstrap
            .process_sources(&cfg, sources)
            .await
            .expect("bootstrap completes");

        let stored = bootstrap
            .wiki
            .read_page(ws, proj, &PagePath::new("concepts/links.md").unwrap())
            .unwrap();
        assert!(!stored.body.contains("[[_global:nope]]"));
        assert!(!stored.body.contains("[[otherproj:notes/missing.md]]"));
        assert!(stored.body.contains("_global:nope"));
        assert!(stored.body.contains("otherproj:notes/missing.md"));
        assert!(
            stored.body.contains("[[otherproj:notes/exists.md]]"),
            "a cross-scope link to an existing page survives: {}",
            stored.body
        );
        assert!(
            stored.body.contains("[[notes/pending.md]]"),
            "a same-project pending link is by design untouched: {}",
            stored.body
        );
    }
}
