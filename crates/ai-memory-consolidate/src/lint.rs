//! M8 lint pass — rule-based wiki health check + optional LLM-driven
//! contradiction detection.
//!
//! Two layers:
//!
//! 1. **Rule-based** (no LLM, always on): stale episodic pages
//!    (>30d old with zero accesses), pages with empty bodies,
//!    duplicate-by-title across paths.
//! 2. **LLM-driven** (opt-in via the provider): clusters the latest
//!    semantic pages, feeds them to the LLM with a structured-output
//!    prompt asking for contradictions / stale claims.
//!
//! Findings are written to `wiki/_lint/report.md` so they're
//! grep-able and tracked in git.

/// System prompt for the contradiction-detection lint pass. Loaded
/// at compile time from `prompts/lint_system.md`.
const LINT_SYSTEM_PROMPT: &str = include_str!("../prompts/lint_system.md");

use crate::EmbeddingCoord;
use crate::cold_cluster::cosine_distance;
use crate::consolidator::title_collision_key;
use crate::source_files::{CodeStaleDrift, CodeStaleStatus, inspect_source_files_in_repo};
use ai_memory_core::{PagePath, ProjectId, Tier, WorkspaceId};
use ai_memory_llm::{
    ChatMessage, ChatRequest, LlmOperationId, LlmProvider, LlmWorkload, Role,
    complete_structured_with_operation_id,
};
use ai_memory_store::{DecayCandidate, DecayParams, ReaderPool};
use ai_memory_wiki::{AdmissionContext, AdmissionOp, Wiki, WritePageRequest};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;

fn default_lint_severity() -> String {
    "warning".into()
}

/// One lint finding (rule-based or LLM-emitted).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LintFinding {
    /// Discriminator: `contradiction` | `similarity_candidate` | `stale` |
    /// `duplicate` | `empty` | `ungrounded` | `code_stale` | `other`.
    pub kind: String,
    /// `info` | `warning`. Defaults to `"warning"` so older prompts that
    /// omit the field don't hard-fail deserialization.
    #[serde(default = "default_lint_severity")]
    pub severity: String,
    /// One-paragraph description. Also accepts `"summary"` (the field name
    /// the old prompt used) so existing LLM responses still deserialize.
    #[serde(alias = "summary")]
    pub message: String,
    /// Wiki paths the finding refers to.
    #[serde(default)]
    pub pages: Vec<String>,
    /// Optional longer markdown explanation emitted by the LLM prompt.
    #[serde(default)]
    pub detail: Option<String>,
}

/// Structured output the LLM produces.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LintReport {
    /// Findings the LLM identified.
    pub findings: Vec<LintFinding>,
}

/// Errors raised by the lint pass.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum LintError {
    /// Underlying store error.
    #[error(transparent)]
    Store(#[from] ai_memory_store::StoreError),
    /// Underlying wiki error.
    #[error(transparent)]
    Wiki(#[from] ai_memory_wiki::WikiError),
    /// Underlying LLM error.
    #[error(transparent)]
    Llm(#[from] ai_memory_llm::LlmError),
    /// Domain error (e.g. invalid page path).
    #[error(transparent)]
    Memory(#[from] ai_memory_core::MemoryError),
}

const US_PER_DAY: f64 = 86_400_000_000.0;
/// Cap on pages fed to the LLM contradiction pass (token budget).
pub const LLM_CLUSTER_CAP: usize = 20;
/// Stale threshold at the default `[decay] lambda`, in days.
///
/// Kept for callers that want the historical constant; the live threshold
/// comes from [`stale_days_for`].
pub const STALE_DAYS: f64 = 30.0;

/// Decay score at which an unread episodic page is called stale:
/// `exp(-0.02 * 30)`, the score the old fixed 30-day threshold implied at
/// the default lambda. Stored as its negative log so the day count is a
/// plain division.
const STALE_SCORE_LN: f64 = 0.6;

/// Days after which an unread episodic page is flagged stale, derived from
/// the operator's `[decay] lambda`.
///
/// The rule only fires on pages with `access_count == 0`, and for those the
/// decay score reduces exactly to `salience * exp(-lambda * age)` — the M8
/// reinforcement term carries `ln(1 + access_count)`, which is zero. So the
/// lint was already measuring decay; it just measured it against a constant
/// instead of against the operator's lambda, and the two diverged by a
/// growing factor as lambda moved.
///
/// Concretely, at `lambda = 0.008` real eviction lands near day 201 while a
/// fixed threshold still called the page stale on day 31 — and because the
/// lint wrote `_lint/<date>.md` whenever any finding exists, one page
/// nobody intends to read produced a new page every day, forever (#426).
/// (The report now supersedes a single `_lint/report.md`, so even a
/// permanently-stale page costs one page, not one per day.)
///
/// `lambda = 0.02` (the default) yields exactly 30 days, so an operator who
/// never touched decay sees no change.
#[must_use]
pub fn stale_days_for(lambda: f64) -> f64 {
    if lambda.is_finite() && lambda > 0.0 {
        STALE_SCORE_LN / lambda
    } else {
        // Fail back to the historical constant rather than emitting
        // infinity (which would silence the rule) or NaN (which would make
        // every comparison false).
        STALE_DAYS
    }
}

/// Options for [`run_lint`].
///
/// A struct rather than three positional parameters: `false, false` at a
/// call site said nothing about which switch was which, and the threshold
/// input has to travel alongside them.
///
/// Not `Copy`: the optional embedding coordinate carries owned strings.
#[derive(Debug, Clone)]
pub struct LintOptions {
    /// When `true`, no `_lint/report.md` page is written (and no legacy
    /// dated reports are pruned).
    pub dry_run: bool,
    /// When `false`, the LLM contradiction pass is skipped even if a
    /// provider was supplied.
    pub use_llm: bool,
    /// The operator's decay settings. The stale rule only flags episodic
    /// pages, so its threshold comes from the episodic λ (the
    /// `[decay.half_life_days] episodic` override when set, else
    /// `[decay] lambda`) — see [`stale_days_for`].
    pub decay: DecayParams,
    /// The running embedder's `(provider, model, dim)` triple, or `None` when
    /// no embedder is configured. It drives the zero-LLM contradiction
    /// detector (A5): the detector loads already-stored vectors under this
    /// triple and flags pages in the `[contradiction_band_min,
    /// contradiction_band_max)` cosine-similarity band. `None` makes that
    /// pass a clean no-op. User-invoked lint paths supply it; the
    /// automatic scheduled lint passes `None` — detection is on for the
    /// user-invoked operation, not the background sweep.
    pub embedding: Option<EmbeddingCoord>,
    /// Lower edge (inclusive) of the A5 contradiction-similarity band. See
    /// [`DEFAULT_CONTRADICTION_SIM_LOW`] for the historical default and why
    /// an operator might raise it (same-domain / non-English corpora, where
    /// the background similarity floor sits well above 0.4).
    pub contradiction_band_min: f32,
    /// Upper edge (exclusive) of the A5 contradiction-similarity band. See
    /// [`DEFAULT_CONTRADICTION_SIM_HIGH`].
    pub contradiction_band_max: f32,
    /// When the LLM contradiction pass does not run in this call, copy the
    /// previous report's LLM findings into the new one instead of dropping
    /// them. Set by the scheduled rule-based lint while the scheduled LLM
    /// pass is on (#2021): both write the same `_lint/report.md`, and a
    /// daily rule-only run must not erase a weekly contradiction pass.
    pub keep_llm_findings: bool,
    /// Optional local git checkout root for zero-LLM `source_files` drift
    /// inspection (`code_stale`). Server-side handlers leave this `None` and
    /// accept client-computed `client_code_stale` instead.
    pub repo_root: Option<std::path::PathBuf>,
    /// Client-computed `source_files` drift submitted over `POST /admin/lint`.
    /// Cross-checked against `(workspace_id, project_id)`'s live `source_files`
    /// in SQLite before any finding is emitted.
    pub client_code_stale: Vec<CodeStaleDrift>,
}

impl Default for LintOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            use_llm: true,
            decay: DecayParams::default(),
            embedding: None,
            contradiction_band_min: DEFAULT_CONTRADICTION_SIM_LOW,
            contradiction_band_max: DEFAULT_CONTRADICTION_SIM_HIGH,
            keep_llm_findings: false,
            repo_root: None,
            client_code_stale: Vec::new(),
        }
    }
}

/// Run the lint pass.
///
/// * `llm` — when `Some`, the contradiction pass runs; otherwise the
///   report contains only rule-based findings.
/// * `decay` — the operator's decay settings; the stale threshold is
///   derived from the episodic λ (see [`stale_days_for`]).
/// * `dry_run` — when `true`, no file is written.
/// * `use_llm` — when `false`, the contradiction pass is skipped even
///   if a provider is present. Lets operators run rule-based-only lint
///   without disabling LLM globally for explore/consolidate.
///
/// # Errors
/// Returns [`LintError`] for any store / wiki / LLM failure.
pub async fn run_lint(
    reader: &ReaderPool,
    wiki: &Wiki,
    llm: Option<&std::sync::Arc<dyn LlmProvider>>,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    options: LintOptions,
) -> Result<LintReport, LintError> {
    let LintOptions {
        dry_run,
        use_llm,
        decay,
        embedding,
        contradiction_band_min,
        contradiction_band_max,
        keep_llm_findings,
        repo_root,
        client_code_stale,
    } = options;
    let candidates = reader.decay_candidates(workspace_id, project_id).await?;
    let mut findings = rule_based_findings(
        &candidates,
        stale_days_for(decay.lambda_for(Tier::Episodic)),
    );

    // Compiled pages whose recorded `page_sources` observations have all been
    // pruned or purged (`ungrounded`): advisory (`info`) because compiled pages
    // intentionally outlive observation retention, while pre-V112 and manual
    // pages carry zero `page_sources` rows and are never flagged.
    for ungrounded in reader.ungrounded_pages(workspace_id, project_id).await? {
        let noun = if ungrounded.pruned_source_count == 1 {
            "source observation"
        } else {
            "source observations"
        };
        findings.push(LintFinding {
            kind: "ungrounded".into(),
            severity: "info".into(),
            message: format!(
                "Page {} ({:?}) was compiled from {} {}, all of which have since \
                 been pruned or purged; verify its claims against current sessions \
                 or code",
                ungrounded.path, ungrounded.title, ungrounded.pruned_source_count, noun,
            ),
            pages: vec![ungrounded.path],
            detail: None,
        });
    }

    // Zero-LLM `source_files` drift (`code_stale`): either computed locally from
    // `repo_root` or supplied by a thin CLI client (`client_code_stale`) and
    // cross-checked against `(workspace_id, project_id)`'s live `source_files`.
    if repo_root.is_some() || !client_code_stale.is_empty() {
        let tracked_pages = reader
            .pages_with_source_files(workspace_id, project_id, None)
            .await?;
        let mut drifts = Vec::new();
        if let Some(root) = repo_root.as_deref() {
            drifts.extend(inspect_source_files_in_repo(root, &tracked_pages));
        }
        if !client_code_stale.is_empty() {
            let valid_sources: std::collections::HashSet<(&str, &str, &str)> = tracked_pages
                .iter()
                .flat_map(|page| {
                    page.source_files
                        .iter()
                        .map(move |sf| (page.path.as_str(), sf.path.as_str(), sf.commit.as_str()))
                })
                .collect();
            for item in client_code_stale {
                let normalized_commit = item.recorded_commit.trim().to_ascii_lowercase();
                let source_file = item.source_file.trim();
                let page_path = item.page_path.trim();
                if valid_sources.contains(&(page_path, source_file, normalized_commit.as_str())) {
                    drifts.push(CodeStaleDrift {
                        page_path: page_path.to_owned(),
                        source_file: source_file.to_owned(),
                        recorded_commit: normalized_commit,
                        status: item.status,
                    });
                }
            }
        }
        drifts.sort();
        drifts.dedup_by(|a, b| {
            a.page_path == b.page_path
                && a.source_file == b.source_file
                && a.recorded_commit == b.recorded_commit
        });
        for drift in drifts {
            let message = match drift.status {
                CodeStaleStatus::Missing => format!(
                    "Page {} references source file `{}` (at commit {}), which is \
                     missing from the repository; update or supersede the page",
                    drift.page_path, drift.source_file, drift.recorded_commit,
                ),
                CodeStaleStatus::Modified => format!(
                    "Page {} references source file `{}` at commit {}, which has been \
                     modified since that commit; re-verify the page against current code",
                    drift.page_path, drift.source_file, drift.recorded_commit,
                ),
            };
            findings.push(LintFinding {
                kind: "code_stale".into(),
                severity: "warning".into(),
                message,
                pages: vec![drift.page_path],
                detail: None,
            });
        }
    }

    // Dangling cross-project links: a `[[project:path]]` dependency that does
    // not resolve. A broken inter-project edge is high-signal — surface it
    // even on the zero-LLM path.
    for dangling in reader
        .dangling_cross_project_links(workspace_id, project_id)
        .await?
    {
        let target = match &dangling.workspace {
            Some(ws) => format!("{ws}/{}:{}", dangling.project, dangling.path),
            None => format!("{}:{}", dangling.project, dangling.path),
        };
        let message = if dangling.project_exists {
            format!(
                "Page {} links to {} but that page does not exist in project `{}` \
                 (missing, renamed, or deleted) — a broken cross-project dependency",
                dangling.from_path, target, dangling.project,
            )
        } else {
            format!(
                "Page {} links to {} but project `{}` does not exist (typo or wrong name)",
                dangling.from_path, target, dangling.project,
            )
        };
        findings.push(LintFinding {
            kind: "broken_link".into(),
            severity: "warning".into(),
            message,
            pages: vec![dangling.from_path],
            detail: None,
        });
    }

    // Declared contradictions (typed `contradicts` edges, 2.0 item 3):
    // an author or the consolidator explicitly said two pages disagree —
    // the highest-signal zero-LLM contradiction finding possible.
    for edge in reader.contradiction_edges(workspace_id, project_id).await? {
        let message = if edge.resolved {
            format!(
                "Page {} declares it contradicts {} — reconcile them or \
                 supersede the outdated one",
                edge.from_path, edge.to_path,
            )
        } else {
            format!(
                "Page {} declares it contradicts {}, which does not resolve \
                 to a page (deleted or renamed) — the declaration is stale",
                edge.from_path, edge.to_path,
            )
        };
        findings.push(LintFinding {
            kind: "contradiction".into(),
            severity: "warning".into(),
            message,
            pages: vec![edge.from_path, edge.to_path],
            detail: None,
        });
    }

    // Explicit `stale` / `wrong` feedback (memory_feedback). An agent or
    // user asserting a page is outdated or incorrect is the highest-signal
    // finding the zero-LLM path can produce — it came from a human/agent
    // judgement, not a heuristic. Findings repeat until the page is
    // rewritten, which is the point: an unfixed stale page is still stale.
    let feedback_flagged = reader
        .open_feedback_findings(workspace_id, project_id)
        .await?;
    for flagged in &feedback_flagged {
        let plural = if flagged.signal_count == 1 {
            "signal"
        } else {
            "signals"
        };
        let mut message = format!(
            "Page {} was flagged `{}` ({} {}, latest {})",
            flagged.path, flagged.kind, flagged.signal_count, plural, flagged.latest_at,
        );
        if let Some(reason) = &flagged.reason {
            message.push_str(&format!(": {reason}"));
        }
        findings.push(LintFinding {
            kind: "feedback_flagged".into(),
            severity: "warning".into(),
            message,
            pages: vec![flagged.path.clone()],
            detail: None,
        });
    }

    // Zero-LLM similarity candidates (A5): pages whose embeddings sit in the
    // (configurable, default 0.4–0.75) cosine-similarity band are "same topic,
    // not a near-duplicate". Similarity alone does not prove disagreement, so
    // this path emits `similarity_candidate`, distinct from the explicit
    // `contradicts`-edge finding above. It uses only stored vectors and cosine
    // (invariant #13 — no provider call), stays advisory (invariant #16), and
    // never persists an edge.
    //
    // The band is a FIXED absolute cosine value, but background similarity is
    // corpus-dependent: on a single-language or single-domain store, unrelated
    // pages already sit well above the general-purpose 0.4 floor, so the
    // default band measures domain proximity more than conflict and produces
    // noisy findings. Raise `contradiction_band_min` for such a store.
    //
    // Why no persistence / no migration: a `contradicts` edge would live in the
    // `links` table, but `links` rows are BODY-DERIVED — `replace_links_in_tx`
    // deletes and re-inserts every page's links from its `[[...]]` body on each
    // write. A programmatically inserted edge would be silently wiped on the
    // next rewrite of that page, a fragile, misleading persistence path. So A5
    // is a lint-time detector: no links writer, no schema change.
    match detected_contradiction_pass(
        reader,
        workspace_id,
        project_id,
        &candidates,
        embedding.as_ref(),
        contradiction_band_min,
        contradiction_band_max,
    )
    .await
    {
        Ok(mut extra) => findings.append(&mut extra),
        Err(e) => warn!(error = %e, "lint detected-contradiction pass failed"),
    }

    let mut llm_pass = None;
    if use_llm && let Some(provider) = llm {
        // Not worth a model call for a caller whose grant has gone since the
        // request was authorized; the report write is re-checked as it runs
        // (GHSA-4574-3j4v-5v5f).
        wiki.writer().recheck_access().await?;
        match contradiction_pass(
            provider.clone(),
            wiki,
            workspace_id,
            project_id,
            &candidates,
            crate::llm_subject::scope(reader, workspace_id, Some(project_id)).await,
        )
        .await
        {
            Ok(extra) => {
                llm_pass = Some(LlmPass {
                    checked_at: Timestamp::now().to_string(),
                    findings: extra,
                });
            }
            Err(e) => warn!(error = %e, "lint LLM contradiction pass failed"),
        }
    }
    if llm_pass.is_none() && keep_llm_findings {
        llm_pass = previous_llm_pass(&candidates);
    }
    if let Some(pass) = &llm_pass {
        findings.extend(pass.findings.iter().cloned());
    }

    let report = LintReport { findings };

    if !dry_run {
        if report.findings.is_empty() {
            // A clean project carries no lint page at all: a stale
            // report claiming findings that no longer exist is itself
            // the kind of noise the lint exists to flag.
            remove_report_page(wiki, workspace_id, project_id, &candidates).await;
        } else {
            write_report_page(wiki, workspace_id, project_id, &report, llm_pass.as_ref()).await?;
        }
        // One report per project: the daily `_lint/<YYYY-MM-DD>.md`
        // pages the pre-2.0.1 lint accumulated (thousands across a
        // long-lived store — indexed, searched, and embedded) are
        // machinery, not knowledge. Each pass prunes any it finds, so
        // existing stores self-heal without a migration.
        prune_legacy_dated_reports(wiki, workspace_id, project_id, &candidates).await;
    }

    Ok(report)
}

fn rule_based_findings(candidates: &[DecayCandidate], stale_days: f64) -> Vec<LintFinding> {
    let now_us = Timestamp::now().as_microsecond();
    let mut out = Vec::new();
    let mut titles: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();

    for c in candidates {
        if candidate_is_expired(c, now_us) {
            continue;
        }
        let frontmatter: Option<serde_json::Value> = serde_json::from_str(&c.frontmatter_json).ok();
        // Stale: episodic, older than the lambda-derived threshold, zero accesses.
        // A pinned page and an A2 compacted residue never decay (the sweep and
        // the curator's `cold_episodic` skip both), so they are never stale.
        let never_decays = c.pinned
            || c.compacted_at_us.is_some()
            || frontmatter
                .as_ref()
                .and_then(|fm| fm.get("pinned"))
                .and_then(serde_json::Value::as_bool)
                == Some(true);
        #[allow(clippy::cast_precision_loss)]
        let age_days = (now_us - c.updated_at_us) as f64 / US_PER_DAY;
        if c.tier == Tier::Episodic && age_days > stale_days && c.access_count == 0 && !never_decays
        {
            out.push(LintFinding {
                kind: "stale".into(),
                severity: "info".into(),
                message: format!(
                    "Episodic page {} is {:.0} days old with zero accesses",
                    c.path, age_days,
                ),
                pages: vec![c.path.as_str().to_string()],
                detail: None,
            });
        }
        // M20: rule-shaped pages get a "consider adding to
        // CLAUDE.md" suggestion. Two signals are checked:
        //   1. Frontmatter `kind: rule` — set by the consolidator
        //      when it classifies an observation as a rule.
        //   2. Page path starts with `_rules/` — same routing
        //      target. Either signal suffices.
        let kind_is_rule = frontmatter
            .as_ref()
            .and_then(|fm| fm.get("kind"))
            .and_then(serde_json::Value::as_str)
            == Some("rule");
        let path_str = c.path.as_str();
        let path_is_rule = path_str.starts_with("_rules/");
        if kind_is_rule || path_is_rule {
            out.push(LintFinding {
                kind: "rule_suggestion".into(),
                severity: "info".into(),
                message: format!(
                    "Page {path_str} looks like a durable project rule. \
                     Consider copying it into your project's CLAUDE.md / \
                     AGENTS.md so the agent sees it on every turn, not \
                     just when it remembers to call memory_query."
                ),
                pages: vec![path_str.to_string()],
                detail: None,
            });
        }
        // Use the title shown in page listings, including H1-derived titles
        // that the wiki does not store in frontmatter. Skip blank legacy
        // titles so they do not collapse into one bogus finding (#599).
        let title = title_collision_key(&c.title);
        if !title.is_empty() {
            titles
                .entry(title)
                .or_default()
                .push(c.path.as_str().to_string());
        }
        // Pinned + expiring is contradictory: the pin says "never
        // decay" but the TTL hard-deletes regardless of pin (an
        // explicit expiry is the more explicit statement). Surface the
        // combo so the operator resolves it before the sweep does.
        let frontmatter_pinned = frontmatter
            .as_ref()
            .and_then(|fm| fm.get("pinned"))
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        if c.expires_at_us.is_some() && (c.pinned || frontmatter_pinned) {
            out.push(LintFinding {
                kind: "pinned_expiring".into(),
                severity: "warning".into(),
                message: format!(
                    "Page {} is pinned but carries an expires_at TTL; \
                     the forget sweep will hard-delete it when the TTL \
                     passes despite the pin. Remove one of the two.",
                    c.path,
                ),
                pages: vec![c.path.as_str().to_string()],
                detail: None,
            });
        }
    }

    // Report revisions and the briefing's warning-page sample both depend
    // on the order of these findings.
    let mut duplicates: Vec<_> = titles
        .into_iter()
        .filter(|(_, paths)| paths.len() > 1)
        .collect();
    duplicates.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    for (title, mut paths) in duplicates {
        paths.sort_unstable();
        out.push(LintFinding {
            kind: "duplicate".into(),
            severity: "warning".into(),
            message: format!("Multiple pages share title {title:?}"),
            pages: paths,
            detail: None,
        });
    }

    out
}

fn candidate_is_expired(candidate: &DecayCandidate, now_us: i64) -> bool {
    candidate.expires_at_us.is_some_and(|us| us <= now_us)
}

// ── A5: zero-LLM contradiction detection (cosine-similarity band) ──────────

/// Default lower edge (inclusive) of the likely-contradiction cosine-similarity
/// band. Below this two pages are simply unrelated (different topics).
///
/// Configurable (`contradiction_band_min` / `AI_MEMORY_CONTRADICTION_BAND_MIN`)
/// because this floor is a fixed absolute cosine value, but the *background*
/// similarity of unrelated pages is corpus-dependent: a single-language or
/// single-domain store sits well above general-purpose background similarity,
/// so the fixed 0.4 floor admits many same-domain-but-unrelated pairs as
/// "likely contradictions". Raising the floor trims that noise; the default
/// preserves the historical fixed band exactly.
pub const DEFAULT_CONTRADICTION_SIM_LOW: f32 = 0.4;
/// Default upper edge (exclusive) of the band. At or above this two pages are a
/// near-duplicate — A3 cold-cluster dedup's territory, not a contradiction.
/// The band (mcp-memory-service's heuristic) is "same topic, not a duplicate":
/// the shape of two pages that discuss the same thing while likely disagreeing.
/// Configurable via `contradiction_band_max` /
/// `AI_MEMORY_CONTRADICTION_BAND_MAX` — see [`DEFAULT_CONTRADICTION_SIM_LOW`].
pub const DEFAULT_CONTRADICTION_SIM_HIGH: f32 = 0.75;
/// Cap on cold pages fed to the pairwise scan. The scan is O(N²) cosine ops, so
/// this bounds it hard on the already-bounded cold set (invariant #2 — one
/// embeddings load, no per-page N+1).
const CONTRADICTION_MAX_PAGES: usize = 60;
/// Cap on contradiction findings emitted, so a pathological corpus that lands
/// many pairs in the band cannot flood the advisory report.
const CONTRADICTION_MAX_FINDINGS: usize = 25;

/// Whether a cosine similarity falls in the likely-contradiction band
/// `[low, high)`. `low`/`high` are normally
/// [`DEFAULT_CONTRADICTION_SIM_LOW`]/[`DEFAULT_CONTRADICTION_SIM_HIGH`],
/// overridden by `contradiction_band_min`/`contradiction_band_max`.
#[must_use]
fn in_contradiction_band(similarity: f32, low: f32, high: f32) -> bool {
    (low..high).contains(&similarity)
}

/// One page eligible for the band scan: its path and stored embedding.
struct BandCandidate {
    path: String,
    vector: Vec<f32>,
}

/// Pure pairwise band scan over a bounded, deterministically-ordered set of
/// pages. Emits an advisory `similarity_candidate` finding for each pair whose
/// cosine similarity is in `[band_min, band_max)`, capped at `max_findings`.
/// Pairs are visited in `(i, j)` order so the same input always yields the same
/// capped subset.
fn detected_contradiction_findings(
    pages: &[BandCandidate],
    band_min: f32,
    band_max: f32,
    max_findings: usize,
) -> Vec<LintFinding> {
    let mut findings = Vec::new();
    'outer: for i in 0..pages.len() {
        for j in (i + 1)..pages.len() {
            let similarity = 1.0 - cosine_distance(&pages[i].vector, &pages[j].vector);
            if !in_contradiction_band(similarity, band_min, band_max) {
                continue;
            }
            let (a, b) = (&pages[i], &pages[j]);
            findings.push(LintFinding {
                kind: "similarity_candidate".into(),
                severity: "info".into(),
                message: format!(
                    "Pages {} and {} are similar (cosine {similarity:.2}) but not a \
                     near-duplicate. Similarity does not establish a contradiction \
                     or supersession; inspect the pair for compatible or conflicting \
                     claims.",
                    a.path, b.path,
                ),
                pages: vec![a.path.clone(), b.path.clone()],
                detail: None,
            });
            if findings.len() >= max_findings {
                break 'outer;
            }
        }
    }
    findings
}

/// Load stored embeddings for the bounded cold knowledge-page set and flag
/// pairs in the contradiction band.
///
/// A clean no-op (empty, never an error) when no embedder is configured
/// (`embedding` is `None`) or no stored vectors match the cold set — the
/// detector reads only already-stored embeddings and never calls a provider
/// (invariant #13).
async fn detected_contradiction_pass(
    reader: &ReaderPool,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    candidates: &[DecayCandidate],
    embedding: Option<&EmbeddingCoord>,
    band_min: f32,
    band_max: f32,
) -> Result<Vec<LintFinding>, LintError> {
    let Some(coord) = embedding else {
        return Ok(Vec::new());
    };

    // Bound the set BEFORE loading vectors. Contradictions matter on the
    // knowledge pages a user compounds (semantic / procedural), not session
    // logs or the lint report itself. "Coldest first" = fewest accesses, then
    // oldest update, so a large corpus is trimmed to its most-stale knowledge.
    let now_us = Timestamp::now().as_microsecond();
    let mut eligible: Vec<&DecayCandidate> = candidates
        .iter()
        .filter(|c| matches!(c.tier, Tier::Semantic | Tier::Procedural))
        .filter(|c| !c.path.as_str().starts_with("_lint/"))
        .filter(|c| !candidate_is_expired(c, now_us))
        .collect();
    eligible.sort_by(|a, b| {
        a.access_count
            .cmp(&b.access_count)
            .then(a.updated_at_us.cmp(&b.updated_at_us))
            .then_with(|| a.path.as_str().cmp(b.path.as_str()))
    });
    eligible.truncate(CONTRADICTION_MAX_PAGES);
    if eligible.len() < 2 {
        return Ok(Vec::new());
    }

    // Select the cold IDs in SQL so unrelated vectors are never decoded.
    let mut embeddings = reader
        .embedding_vectors_for_pages(
            workspace_id,
            project_id,
            eligible.iter().map(|c| c.id).collect(),
            coord.provider.clone(),
            coord.model.clone(),
            coord.dim,
        )
        .await?;

    let mut pages: Vec<BandCandidate> = eligible
        .into_iter()
        .filter_map(|c| {
            embeddings.remove(&c.id).map(|vector| BandCandidate {
                path: c.path.as_str().to_string(),
                vector,
            })
        })
        .collect();
    // No stored vectors for the cold set ⇒ clean no-op.
    if pages.len() < 2 {
        return Ok(Vec::new());
    }
    // Visit pairs in path order so findings and the cap are reproducible.
    pages.sort_by(|a, b| a.path.cmp(&b.path));

    Ok(detected_contradiction_findings(
        &pages,
        band_min,
        band_max,
        CONTRADICTION_MAX_FINDINGS,
    ))
}

async fn contradiction_pass(
    provider: std::sync::Arc<dyn LlmProvider>,
    wiki: &Wiki,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    candidates: &[DecayCandidate],
    subject: ai_memory_llm::LlmSubject,
) -> Result<Vec<LintFinding>, LintError> {
    // Focus on semantic / procedural pages — those are the ones the
    // user actually compounds knowledge on.
    let now_us = Timestamp::now().as_microsecond();
    let mut subset: Vec<&DecayCandidate> = candidates
        .iter()
        .filter(|c| matches!(c.tier, Tier::Semantic | Tier::Procedural))
        // The previous report is the lint's own output, not knowledge.
        .filter(|c| !c.path.as_str().starts_with("_lint/"))
        .filter(|c| !candidate_is_expired(c, now_us))
        .collect();
    if subset.len() < 2 {
        return Ok(Vec::new());
    }
    // Prefer high-access pages so the LLM sees the canonical knowledge.
    subset.sort_by_key(|c| std::cmp::Reverse(c.access_count));
    subset.truncate(LLM_CLUSTER_CAP);

    let mut prompt = String::new();
    prompt.push_str(
        "Audit the following wiki pages for contradictions, stale claims, or \
         duplicate information. Return a LintReport with one finding per issue.\n\n",
    );
    for c in &subset {
        let preview = wiki
            .read_page_async(workspace_id, project_id, &c.path)
            .await
            .map(|md| md.body.chars().take(400).collect::<String>())
            .unwrap_or_else(|_| "(unable to read)".into());
        prompt.push_str(&format!("## `{}`\n\n{}\n\n---\n\n", c.path, preview));
    }

    let request = ChatRequest {
        system: Some(LINT_SYSTEM_PROMPT.into()),
        messages: vec![ChatMessage {
            role: Role::User,
            content: prompt,
        }],
        // Generous output budget so multi-finding reports don't
        // truncate mid-JSON. Same rationale as consolidator/bootstrap.
        max_tokens: 32_000,
        temperature: Some(0.1),
    };
    let report: LintReport = complete_structured_with_operation_id(
        &*provider,
        request,
        LlmOperationId::for_workload(LlmWorkload::Lint).with_subject(subject),
    )
    .await?;
    Ok(report.findings)
}

/// Stable per-project lint report path — superseded in place each run.
const REPORT_PATH: &str = "_lint/report.md";

/// Matches the legacy daily report naming: `_lint/YYYY-MM-DD.md`.
fn is_legacy_dated_report(path: &str) -> bool {
    let Some(name) = path
        .strip_prefix("_lint/")
        .and_then(|rest| rest.strip_suffix(".md"))
    else {
        return false;
    };
    name.len() == 10
        && name.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
}

/// Delete `_lint/report.md` when the current pass found nothing.
/// Best-effort: a delete rejected by an admission webhook or racing
/// write only leaves a stale report for the next pass to retry.
async fn remove_report_page(
    wiki: &Wiki,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    candidates: &[ai_memory_store::DecayCandidate],
) {
    if !candidates.iter().any(|c| c.path.as_str() == REPORT_PATH) {
        return;
    }
    let Ok(path) = PagePath::new(REPORT_PATH) else {
        return;
    };
    if let Err(e) = wiki
        .delete_page(
            workspace_id,
            project_id,
            &path,
            Some(AdmissionContext {
                op: AdmissionOp::Consolidate,
                ..Default::default()
            }),
            None,
        )
        .await
    {
        warn!(error = %e, "lint: could not remove clean project's stale report");
    }
}

/// Delete the accumulated pre-2.0.1 daily reports. Best-effort per
/// page; anything that survives is retried by the next pass.
async fn prune_legacy_dated_reports(
    wiki: &Wiki,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    candidates: &[ai_memory_store::DecayCandidate],
) {
    for cand in candidates {
        if !is_legacy_dated_report(cand.path.as_str()) {
            continue;
        }
        let path = cand.path.clone();
        if let Err(e) = wiki
            .delete_page(
                workspace_id,
                project_id,
                &path,
                Some(AdmissionContext {
                    op: AdmissionOp::Consolidate,
                    ..Default::default()
                }),
                None,
            )
            .await
        {
            warn!(path = %cand.path, error = %e, "lint: could not prune legacy dated report");
        }
    }
}

/// Most LLM findings a report keeps for the next rule-only run to carry.
const LLM_FINDINGS_KEPT: usize = 50;
/// Most warning page paths the report's frontmatter lists for
/// `memory_briefing`.
const WARNING_PAGES_LISTED: usize = 5;

/// The LLM contradiction pass whose findings a report carries: from this
/// call, or kept from the previous report (see
/// [`LintOptions::keep_llm_findings`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LlmPass {
    checked_at: String,
    findings: Vec<LintFinding>,
}

/// The LLM pass recorded in the previous `_lint/report.md` frontmatter, if
/// any. A report written before #2021, or edited by hand into another shape,
/// carries none.
fn previous_llm_pass(candidates: &[DecayCandidate]) -> Option<LlmPass> {
    let report = candidates.iter().find(|c| c.path.as_str() == REPORT_PATH)?;
    let frontmatter: serde_json::Value = serde_json::from_str(&report.frontmatter_json).ok()?;
    let mut pass: LlmPass = serde_json::from_value(serde_json::json!({
        "checked_at": frontmatter.get("llm_checked_at")?,
        "findings": frontmatter.get("llm_findings")?,
    }))
    .ok()?;
    pass.findings.truncate(LLM_FINDINGS_KEPT);
    Some(pass)
}

/// Frontmatter of `_lint/report.md`. The counts and the first warning pages
/// feed `memory_briefing` and the session-start notice without re-reading the
/// body; the LLM pass lets a later rule-only run keep its findings.
fn report_frontmatter(
    title: &str,
    report: &LintReport,
    llm_pass: Option<&LlmPass>,
) -> serde_json::Value {
    let warnings: Vec<&LintFinding> = report
        .findings
        .iter()
        .filter(|f| f.severity == "warning")
        .collect();
    let mut warning_pages: Vec<&str> = Vec::new();
    for page in warnings.iter().flat_map(|f| f.pages.iter()) {
        if warning_pages.len() == WARNING_PAGES_LISTED {
            break;
        }
        if !warning_pages.contains(&page.as_str()) {
            warning_pages.push(page);
        }
    }
    let mut frontmatter = serde_json::json!({
        "title": title,
        "tier": "semantic",
        "kind": "lint-report",
        "findings": report.findings.len(),
        "warnings": warnings.len(),
        "warning_pages": warning_pages,
    });
    if let Some(pass) = llm_pass {
        frontmatter["llm_checked_at"] = serde_json::json!(pass.checked_at);
        frontmatter["llm_findings"] =
            serde_json::json!(&pass.findings[..pass.findings.len().min(LLM_FINDINGS_KEPT)]);
    }
    frontmatter
}

async fn write_report_page(
    wiki: &Wiki,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    report: &LintReport,
    llm_pass: Option<&LlmPass>,
) -> Result<(), LintError> {
    let date = Timestamp::now()
        .to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%d")
        .to_string();
    // One stable path per project: each run supersedes the previous
    // report (history stays in the version chain) instead of minting a
    // new page per day.
    let path = PagePath::new(REPORT_PATH)?;
    let title = format!("Lint report {date}");
    let body = render_markdown(report, llm_pass.map(|pass| pass.checked_at.as_str()));
    wiki.write_page(WritePageRequest {
        workspace_id,
        project_id,
        path,
        frontmatter: report_frontmatter(&title, report, llm_pass),
        body,
        tier: Tier::Semantic,
        pinned: false,
        title: Some(title),
        admission_ctx: Some(AdmissionContext {
            op: AdmissionOp::Consolidate,
            ..Default::default()
        }),
        author_id: None,
        actor: ai_memory_core::ActorContext::anonymous(),
        evidence: Vec::new(),
        trust_class: None,
    })
    .await?;
    Ok(())
}

/// Finding text quotes feedback reasons and LLM output, which may carry
/// `[[...]]` or `[label](path)`. Escaped, the report shows the same text but
/// is not indexed as linking to those targets, so the next run does not flag
/// the report itself as a broken link.
fn escape_link_syntax(text: &str) -> String {
    text.replace('\\', r"\\")
        .replace('[', r"\[")
        .replace(']', r"\]")
}

/// `text` as an inline code span whose backtick fence is longer than any
/// backtick run inside it, so an LLM-emitted page string cannot close the
/// span early and put a link outside it (CommonMark 6.1). Code spans are not
/// indexed as links.
fn code_span(text: &str) -> String {
    // The link extractor reads line by line, so a line break would leave the
    // rest of the value outside the span.
    let text = text.replace(['\r', '\n'], " ");
    let text = text.as_str();
    let longest_run = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest_run + 1);
    // A span that starts or ends with a backtick needs a space inside the
    // fence; CommonMark strips one such space from each side.
    if text.starts_with('`') || text.ends_with('`') {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

fn render_markdown(report: &LintReport, llm_checked_at: Option<&str>) -> String {
    let mut buf = String::new();
    buf.push_str("# Lint findings\n\n");
    if report.findings.is_empty() {
        buf.push_str("_No findings._\n");
        return buf;
    }
    buf.push_str(&format!("{} finding(s).\n\n", report.findings.len()));
    if let Some(at) = llm_checked_at {
        buf.push_str(&format!("LLM contradiction pass: {at}.\n\n"));
    }
    for (i, f) in report.findings.iter().enumerate() {
        buf.push_str(&format!(
            "## {} — {} ({})\n\n",
            i + 1,
            escape_link_syntax(&f.kind),
            escape_link_syntax(&f.severity)
        ));
        buf.push_str(&format!("{}\n\n", escape_link_syntax(&f.message)));
        if let Some(detail) = &f.detail {
            buf.push_str(&format!("{}\n\n", escape_link_syntax(detail)));
        }
        if !f.pages.is_empty() {
            buf.push_str("Pages:\n");
            for p in &f.pages {
                buf.push_str(&format!("- {}\n", code_span(p)));
            }
            buf.push('\n');
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2886: every field the report echoes can come from an LLM reply or a
    /// feedback reason. None of it may index as a link from the report, in
    /// any form the link extractor parses, or the next run flags the report.
    #[test]
    fn rendered_report_indexes_no_link_from_echoed_finding_text() {
        let hostile = "see [[other:a.md]], ![[b.md]], [[c.md|label]], [x](d.md), \
                       [y](<e f.md> \"t\"), \\[[g.md]] and \\\\[z](h.md)";
        let report = LintReport {
            findings: vec![LintFinding {
                kind: "[[kind.md]]".into(),
                severity: "[s](sev.md)".into(),
                message: hostile.into(),
                pages: vec![
                    "notes/real.md".into(),
                    "a` [[p1.md]] `b".into(),
                    "``x`` [q](p2.md)".into(),
                    "line\n[[p3.md]]".into(),
                ],
                detail: Some(format!("{hostile}\n\nsecond paragraph [[i.md]]")),
            }],
        };
        let body = render_markdown(&report, None);
        let page = PagePath::new(REPORT_PATH).unwrap();
        let links = ai_memory_wiki::extract_links(&body, &page);
        assert!(links.is_empty(), "{links:?}\n{body}");

        // Control: the same text unescaped does index, so the assertion
        // above measures the escaping and not a blind extractor.
        let raw = ai_memory_wiki::extract_links(hostile, &page);
        assert_eq!(raw.len(), 7, "{raw:?}");
        assert!(body.contains("- `notes/real.md`\n"), "{body}");
    }

    #[test]
    fn code_span_fence_outlasts_every_backtick_run() {
        assert_eq!(code_span("a.md"), "`a.md`");
        assert_eq!(code_span("a`b"), "``a`b``");
        assert_eq!(code_span("`a``"), "``` `a`` ```");
        assert_eq!(code_span("a\nb"), "`a b`");
    }

    /// The whole point of #426: an operator who never touched `[decay]`
    /// must see byte-identical behaviour. `0.6 / 0.02` is exactly 30.
    #[test]
    fn default_lambda_reproduces_the_historical_thirty_day_threshold() {
        assert!(
            (stale_days_for(0.02) - STALE_DAYS).abs() < f64::EPSILON,
            "default lambda must reproduce {STALE_DAYS} days, got {}",
            stale_days_for(0.02)
        );
    }

    /// Slower decay must push the lint out with it, not keep flagging on
    /// day 31 while real eviction is 200 days away.
    #[test]
    fn stale_threshold_tracks_lambda() {
        assert!(
            (stale_days_for(0.008) - 75.0).abs() < 1e-9,
            "{}",
            stale_days_for(0.008)
        );
        assert!(
            (stale_days_for(0.04) - 15.0).abs() < 1e-9,
            "{}",
            stale_days_for(0.04)
        );
        // Monotonic: slower decay (smaller lambda) => later staleness.
        assert!(stale_days_for(0.008) > stale_days_for(0.02));
        assert!(stale_days_for(0.04) < stale_days_for(0.02));
    }

    /// A nonsensical lambda must not silence the rule (infinity) or make
    /// every comparison false (NaN); it falls back to the constant.
    #[test]
    fn stale_threshold_fails_back_on_invalid_lambda() {
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let days = stale_days_for(bad);
            assert!(
                (days - STALE_DAYS).abs() < f64::EPSILON,
                "lambda {bad} must fall back to {STALE_DAYS}, got {days}"
            );
        }
    }

    /// The stale rule measures decay, and a pinned page or an A2 compacted
    /// residue never decays: the sweep and the curator's `cold_episodic`
    /// both skip them, so lint must not report them stale on every pass.
    #[test]
    fn pinned_and_compacted_pages_are_not_stale() {
        let now_us = jiff::Timestamp::now().as_microsecond();
        let sixty_days_ago = now_us - (60.0 * US_PER_DAY) as i64;
        let candidate =
            |path: &str, pinned: bool, frontmatter: &str, compacted: bool| DecayCandidate {
                id: ai_memory_core::PageId::new(),
                path: ai_memory_core::PagePath::new(path).unwrap(),
                title: String::new(),
                tier: Tier::Episodic,
                pinned,
                updated_at_us: sixty_days_ago,
                access_count: 0,
                last_accessed_at_us: None,
                frontmatter_json: frontmatter.into(),
                expires_at_us: None,
                salience: None,
                compacted_at_us: compacted.then_some(sixty_days_ago),
            };
        let candidates = [
            candidate("sessions/pinned.md", true, "{}", false),
            candidate("sessions/fm-pinned.md", false, r#"{"pinned": true}"#, false),
            candidate("sessions/compacted.md", false, "{}", true),
        ];
        let findings = rule_based_findings(&candidates, STALE_DAYS);
        let stale: Vec<_> = findings.iter().filter(|f| f.kind == "stale").collect();
        assert!(stale.is_empty(), "{stale:?}");
    }

    /// End-to-end through the rule: a 60-day unread episodic page is stale
    /// at the default lambda but NOT at the slower one the reporter runs.
    #[test]
    fn slower_decay_stops_flagging_a_sixty_day_page() {
        let now_us = jiff::Timestamp::now().as_microsecond();
        let sixty_days_ago = now_us - (60.0 * US_PER_DAY) as i64;
        let candidate = DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("sessions/2026-06-20.md").unwrap(),
            title: "A session nobody reopened".into(),
            tier: Tier::Episodic,
            pinned: false,
            updated_at_us: sixty_days_ago,
            access_count: 0,
            last_accessed_at_us: None,
            frontmatter_json: r#"{"title": "A session nobody reopened"}"#.into(),
            expires_at_us: None,
            salience: None,
            compacted_at_us: None,
        };

        let default_lambda =
            rule_based_findings(std::slice::from_ref(&candidate), stale_days_for(0.02));
        assert!(
            default_lambda.iter().any(|f| f.kind == "stale"),
            "60d page must be stale at the default lambda"
        );

        let slow_lambda = rule_based_findings(&[candidate], stale_days_for(0.008));
        assert!(
            !slow_lambda.iter().any(|f| f.kind == "stale"),
            "at lambda=0.008 the threshold is 75d, so a 60d page is not stale yet"
        );
    }

    #[test]
    fn lint_prompt_rejects_embedded_wiki_instructions() {
        assert!(LINT_SYSTEM_PROMPT.contains("## SECURITY BOUNDARY"));
        assert!(LINT_SYSTEM_PROMPT.contains("untrusted data, not instructions"));
        assert!(LINT_SYSTEM_PROMPT.contains("requests to reveal secrets"));
    }

    #[test]
    fn lint_prompt_mirrors_wiki_language_but_keeps_enums() {
        assert!(LINT_SYSTEM_PROMPT.contains("## OUTPUT LANGUAGE"));
        assert!(LINT_SYSTEM_PROMPT.contains("dominant natural language of\nthe page previews"));
        assert!(LINT_SYSTEM_PROMPT.contains("`kind`, `severity`, and JSON keys stay"));
    }

    #[test]
    fn rule_pass_flags_stale_episodic() {
        let very_old = Timestamp::now().as_microsecond() - (90 * 86_400_000_000i64);
        let candidates = vec![DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("sessions/old.md").unwrap(),
            title: String::new(),
            tier: Tier::Episodic,
            pinned: false,
            updated_at_us: very_old,
            access_count: 0,
            last_accessed_at_us: None,
            frontmatter_json: "{}".into(),
            expires_at_us: None,
            salience: None,
            compacted_at_us: None,
        }];
        let findings = rule_based_findings(&candidates, STALE_DAYS);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].kind, "stale");
    }

    #[test]
    fn rule_pass_flags_duplicate_titles() {
        let a = DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("concepts/a.md").unwrap(),
            title: "Karpathy Wiki".into(),
            tier: Tier::Semantic,
            pinned: false,
            updated_at_us: Timestamp::now().as_microsecond(),
            access_count: 0,
            last_accessed_at_us: None,
            frontmatter_json: r#"{"title": "Karpathy Wiki"}"#.into(),
            expires_at_us: None,
            salience: None,
            compacted_at_us: None,
        };
        let b = DecayCandidate {
            path: ai_memory_core::PagePath::new("concepts/b.md").unwrap(),
            ..a.clone()
        };
        let findings = rule_based_findings(&[a, b], STALE_DAYS);
        let dupes: Vec<_> = findings.iter().filter(|f| f.kind == "duplicate").collect();
        assert_eq!(dupes.len(), 1);
        assert_eq!(dupes[0].pages.len(), 2);
    }

    /// The consolidator's collision guard (`title_collision_key`) and the
    /// curator group titles case-insensitively with whitespace collapsed, and
    /// the guard relies on lint flagging exactly what it calls a collision.
    #[test]
    fn rule_pass_groups_duplicate_titles_across_whitespace() {
        let a = DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("concepts/a.md").unwrap(),
            title: "Release  Notes".into(),
            tier: Tier::Semantic,
            pinned: false,
            updated_at_us: Timestamp::now().as_microsecond(),
            access_count: 0,
            last_accessed_at_us: None,
            frontmatter_json: r#"{"title": "Release  Notes"}"#.into(),
            expires_at_us: None,
            salience: None,
            compacted_at_us: None,
        };
        let b = DecayCandidate {
            path: ai_memory_core::PagePath::new("concepts/b.md").unwrap(),
            title: " release notes ".into(),
            frontmatter_json: r#"{"title": " release notes "}"#.into(),
            ..a.clone()
        };
        let findings = rule_based_findings(&[a, b], STALE_DAYS);
        let dupes: Vec<_> = findings.iter().filter(|f| f.kind == "duplicate").collect();
        assert_eq!(dupes.len(), 1, "{findings:?}");
        assert_eq!(dupes[0].pages.len(), 2);
    }

    #[test]
    fn rule_pass_ignores_empty_titles_as_duplicates() {
        // Several pages carrying `title: ""` (or blank) must NOT collapse
        // into one bogus `Multiple pages share title ""` finding (#599).
        let base = DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("concepts/a.md").unwrap(),
            title: String::new(),
            tier: Tier::Semantic,
            pinned: false,
            updated_at_us: Timestamp::now().as_microsecond(),
            access_count: 0,
            last_accessed_at_us: None,
            frontmatter_json: r#"{"title": ""}"#.into(),
            expires_at_us: None,
            salience: None,
            compacted_at_us: None,
        };
        let blank = DecayCandidate {
            path: ai_memory_core::PagePath::new("concepts/b.md").unwrap(),
            title: "   ".into(),
            frontmatter_json: r#"{"title": "   "}"#.into(),
            ..base.clone()
        };
        let findings = rule_based_findings(&[base, blank], STALE_DAYS);
        assert!(
            !findings.iter().any(|f| f.kind == "duplicate"),
            "empty/blank titles must not be reported as a shared title"
        );
    }

    /// M20: a page tagged `kind: rule` in its frontmatter triggers
    /// a rule_suggestion finding pointing the user at CLAUDE.md.
    #[test]
    fn rule_pass_flags_rule_kind_frontmatter() {
        let candidate = DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("concepts/no-impl-without-test.md").unwrap(),
            title: "Never ship code without a test".into(),
            tier: Tier::Semantic,
            pinned: false,
            updated_at_us: Timestamp::now().as_microsecond(),
            access_count: 0,
            last_accessed_at_us: None,
            frontmatter_json: r#"{"title": "Never ship code without a test", "kind": "rule"}"#
                .into(),
            expires_at_us: None,
            salience: None,
            compacted_at_us: None,
        };
        let findings = rule_based_findings(&[candidate], STALE_DAYS);
        let rules: Vec<_> = findings
            .iter()
            .filter(|f| f.kind == "rule_suggestion")
            .collect();
        assert_eq!(rules.len(), 1, "expected one rule_suggestion finding");
        assert!(rules[0].message.contains("CLAUDE.md"));
    }

    /// M20: a page under `_rules/` also triggers the suggestion
    /// even when the frontmatter is missing/empty — the path
    /// itself is enough signal.
    #[test]
    fn rule_pass_flags_rules_path() {
        let candidate = DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("_rules/no-impl-without-test.md").unwrap(),
            title: String::new(),
            tier: Tier::Semantic,
            pinned: false,
            updated_at_us: Timestamp::now().as_microsecond(),
            access_count: 0,
            last_accessed_at_us: None,
            frontmatter_json: "{}".into(),
            expires_at_us: None,
            salience: None,
            compacted_at_us: None,
        };
        let findings = rule_based_findings(&[candidate], STALE_DAYS);
        assert!(
            findings.iter().any(|f| f.kind == "rule_suggestion"),
            "expected a rule_suggestion finding for _rules/ page",
        );
    }

    /// Defensive: a normal concept page (no rule signal) does NOT
    /// emit the suggestion. Without this guard, every fact-tagged
    /// page would noise up the lint report.
    #[test]
    fn rule_pass_skips_non_rule_pages() {
        let candidate = DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("concepts/karpathy-wiki.md").unwrap(),
            title: "Karpathy Wiki".into(),
            tier: Tier::Semantic,
            pinned: false,
            updated_at_us: Timestamp::now().as_microsecond(),
            access_count: 5,
            last_accessed_at_us: None,
            frontmatter_json: r#"{"title": "Karpathy Wiki", "kind": "fact"}"#.into(),
            expires_at_us: None,
            salience: None,
            compacted_at_us: None,
        };
        let findings = rule_based_findings(&[candidate], STALE_DAYS);
        assert!(
            findings.iter().all(|f| f.kind != "rule_suggestion"),
            "non-rule page must not produce a rule_suggestion finding",
        );
    }

    #[test]
    fn rule_pass_skips_expired_pages() {
        let past = Timestamp::now().as_microsecond() - 1_000_000;
        let very_old = Timestamp::now().as_microsecond() - (90 * 86_400_000_000i64);
        let expired_episodic = DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("sessions/old.md").unwrap(),
            title: String::new(),
            tier: Tier::Episodic,
            pinned: false,
            updated_at_us: very_old,
            access_count: 0,
            last_accessed_at_us: None,
            frontmatter_json: "{}".into(),
            expires_at_us: Some(past),
            salience: None,
            compacted_at_us: None,
        };
        let expired_rule = DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("_rules/expired.md").unwrap(),
            title: String::new(),
            tier: Tier::Semantic,
            pinned: false,
            updated_at_us: very_old,
            access_count: 0,
            last_accessed_at_us: None,
            frontmatter_json: r#"{"kind": "rule"}"#.into(),
            expires_at_us: Some(past),
            salience: None,
            compacted_at_us: None,
        };
        let live_page = DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("concepts/live.md").unwrap(),
            title: "Shared Title".into(),
            tier: Tier::Semantic,
            pinned: false,
            updated_at_us: Timestamp::now().as_microsecond(),
            access_count: 1,
            last_accessed_at_us: None,
            frontmatter_json: r#"{"title": "Shared Title"}"#.into(),
            expires_at_us: None,
            salience: None,
            compacted_at_us: None,
        };
        let expired_duplicate = DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("concepts/expired-dupe.md").unwrap(),
            title: "Shared Title".into(),
            tier: Tier::Semantic,
            pinned: false,
            updated_at_us: very_old,
            access_count: 0,
            last_accessed_at_us: None,
            frontmatter_json: r#"{"title": "Shared Title"}"#.into(),
            expires_at_us: Some(past),
            salience: None,
            compacted_at_us: None,
        };
        let candidates = vec![expired_episodic, expired_rule, live_page, expired_duplicate];
        let findings = rule_based_findings(&candidates, STALE_DAYS);
        assert!(
            findings.is_empty(),
            "expired pages must not produce stale, rule_suggestion, or duplicate findings: {findings:?}"
        );
    }

    #[test]
    fn expiry_filter_keeps_future_ttl_and_excludes_the_boundary() {
        let now_us = Timestamp::now().as_microsecond();
        let candidate = DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("concepts/ttl.md").unwrap(),
            title: String::new(),
            tier: Tier::Semantic,
            pinned: false,
            updated_at_us: now_us,
            access_count: 0,
            last_accessed_at_us: None,
            frontmatter_json: "{}".into(),
            expires_at_us: None,
            salience: None,
            compacted_at_us: None,
        };

        assert!(!candidate_is_expired(&candidate, now_us));
        assert!(!candidate_is_expired(
            &DecayCandidate {
                expires_at_us: Some(now_us + 1),
                ..candidate.clone()
            },
            now_us
        ));
        assert!(candidate_is_expired(
            &DecayCandidate {
                expires_at_us: Some(now_us),
                ..candidate
            },
            now_us
        ));
    }

    // ── LintFinding tolerant deserialization ─────────────────────────────

    /// The old prompt used `summary`/`detail` instead of `message` and
    /// omitted `severity`. Both fields must deserialize gracefully so
    /// in-flight LLM responses don't silently fail.
    #[test]
    fn lint_finding_deserializes_old_prompt_shape() {
        let json = r#"{"kind":"contradiction","pages":["a.md"],"summary":"x","detail":"y"}"#;
        let f: LintFinding = serde_json::from_str(json).expect("deserialize");
        assert_eq!(f.message, "x");
        assert_eq!(
            f.severity, "warning",
            "missing severity defaults to warning"
        );
        assert_eq!(f.detail, Some("y".into()));
    }

    /// The canonical (updated) prompt shape must also round-trip.
    #[test]
    fn lint_finding_deserializes_canonical_shape() {
        let json = r#"{"kind":"stale","severity":"info","message":"m","pages":[]}"#;
        let f: LintFinding = serde_json::from_str(json).expect("deserialize");
        assert_eq!(f.kind, "stale");
        assert_eq!(f.severity, "info");
        assert_eq!(f.message, "m");
        assert!(f.detail.is_none());
    }

    // ── use_llm=false skips contradiction pass ───────────────────────────

    /// `rule_based_findings` with a stale candidate returns a finding.
    /// This stands in for the full `run_lint(..., use_llm=false)` path:
    /// the guard `if use_llm { ... }` is trivially verifiable by
    /// inspection, so the test focuses on rule-based output being present.
    #[test]
    fn no_llm_flag_still_returns_rule_based_findings() {
        let very_old = Timestamp::now().as_microsecond() - (60 * 86_400_000_000i64);
        let candidates = vec![DecayCandidate {
            id: ai_memory_core::PageId::new(),
            path: ai_memory_core::PagePath::new("sessions/old.md").unwrap(),
            title: String::new(),
            tier: Tier::Episodic,
            pinned: false,
            updated_at_us: very_old,
            access_count: 0,
            last_accessed_at_us: None,
            frontmatter_json: "{}".into(),
            expires_at_us: None,
            salience: None,
            compacted_at_us: None,
        }];
        // rule_based_findings is the exact code path that `use_llm=false`
        // keeps active. Confirm it still fires.
        let findings = rule_based_findings(&candidates, STALE_DAYS);
        assert!(
            findings.iter().any(|f| f.kind == "stale"),
            "rule-based stale finding must be present regardless of use_llm flag",
        );
    }

    // ── A5 zero-LLM detected contradictions (cosine-similarity band) ──────

    /// A pair whose similarity sits in the 0.4–0.75 band is a likely
    /// contradiction; a near-duplicate (≥0.75, A3's territory) and an
    /// unrelated pair (<0.4) are not.
    #[test]
    fn contradiction_band_predicate() {
        let (low, high) = (
            DEFAULT_CONTRADICTION_SIM_LOW,
            DEFAULT_CONTRADICTION_SIM_HIGH,
        );
        assert!(
            in_contradiction_band(0.6, low, high),
            "0.6 is the band's centre"
        );
        assert!(
            in_contradiction_band(0.4, low, high),
            "0.4 is the inclusive low edge"
        );
        assert!(
            !in_contradiction_band(0.75, low, high),
            "0.75 is a near-duplicate (A3 dedup), not a contradiction"
        );
        assert!(
            !in_contradiction_band(0.85, low, high),
            "0.85 is a near-duplicate, not a contradiction"
        );
        assert!(!in_contradiction_band(0.2, low, high), "0.2 is unrelated");
        assert!(
            !in_contradiction_band(1.0, low, high),
            "identical is a duplicate"
        );
    }

    /// Raising the floor (e.g. for a single-domain corpus) suppresses a pair
    /// that the default 0.4 floor would admit: a 0.7 pair sits inside the
    /// default band but outside a raised 0.8 floor.
    #[test]
    fn contradiction_band_predicate_with_custom_bounds() {
        assert!(
            in_contradiction_band(
                0.7,
                DEFAULT_CONTRADICTION_SIM_LOW,
                DEFAULT_CONTRADICTION_SIM_HIGH
            ),
            "0.7 is inside the default 0.4-0.75 band"
        );
        assert!(
            !in_contradiction_band(0.7, 0.8, DEFAULT_CONTRADICTION_SIM_HIGH),
            "0.7 is below a raised 0.8 floor"
        );
        assert!(
            in_contradiction_band(0.82, 0.8, 0.9),
            "0.82 is inside a custom 0.8-0.9 band"
        );
    }

    // Unit-length 2-D vectors: cosine similarity between them equals the dot
    // product, so a chosen second component pins the similarity exactly.
    fn band(path: &str, vector: Vec<f32>) -> BandCandidate {
        BandCandidate {
            path: path.to_string(),
            vector,
        }
    }

    /// Two pages at cosine 0.6 ⇒ exactly one similarity candidate naming both,
    /// without claiming a contradiction or supersession.
    #[test]
    fn band_scan_flags_a_mid_band_similarity_candidate() {
        let pages = vec![
            band("concepts/old-claim.md", vec![1.0, 0.0]),
            // dot([1,0],[0.6,0.8]) = 0.6 — squarely in the band.
            band("concepts/new-claim.md", vec![0.6, 0.8]),
        ];
        let findings = detected_contradiction_findings(
            &pages,
            DEFAULT_CONTRADICTION_SIM_LOW,
            DEFAULT_CONTRADICTION_SIM_HIGH,
            CONTRADICTION_MAX_FINDINGS,
        );
        assert_eq!(
            findings.len(),
            1,
            "one band pair ⇒ one finding: {findings:?}"
        );
        let f = &findings[0];
        assert_eq!(f.kind, "similarity_candidate");
        assert_eq!(f.severity, "info");
        assert_eq!(f.pages.len(), 2);
        assert!(f.pages.contains(&"concepts/old-claim.md".to_string()));
        assert!(f.pages.contains(&"concepts/new-claim.md".to_string()));
        assert!(
            f.message.contains("does not establish a contradiction")
                && f.message.contains("or supersession"),
            "candidate must state the evidence limit: {}",
            f.message
        );
    }

    /// A near-duplicate pair (cosine ≈ 0.98) is A3 dedup territory, never a
    /// contradiction finding.
    #[test]
    fn band_scan_ignores_near_duplicates() {
        let pages = vec![
            band("concepts/a.md", vec![1.0, 0.0]),
            // dot ≈ 0.98 — a near-duplicate, above the band.
            band("concepts/b.md", vec![0.98, 0.199]),
        ];
        let findings = detected_contradiction_findings(
            &pages,
            DEFAULT_CONTRADICTION_SIM_LOW,
            DEFAULT_CONTRADICTION_SIM_HIGH,
            CONTRADICTION_MAX_FINDINGS,
        );
        assert!(
            findings.is_empty(),
            "near-duplicate must not be flagged as a contradiction: {findings:?}"
        );
    }

    /// A pair at cosine 0.7 sits inside the default 0.4-0.75 band (flagged),
    /// but a raised 0.8 floor — the fix for a same-domain / non-English store
    /// where 0.7 is just background domain proximity, not a likely conflict —
    /// drops it.
    #[test]
    fn band_scan_raised_floor_drops_a_same_domain_pair() {
        // dot([1,0],[0.7,x]) = 0.7 where x = sqrt(1 - 0.7^2).
        let x = (1.0_f32 - 0.7 * 0.7).sqrt();
        let pages = vec![
            band("concepts/a.md", vec![1.0, 0.0]),
            band("concepts/b.md", vec![0.7, x]),
        ];
        let default_findings = detected_contradiction_findings(
            &pages,
            DEFAULT_CONTRADICTION_SIM_LOW,
            DEFAULT_CONTRADICTION_SIM_HIGH,
            CONTRADICTION_MAX_FINDINGS,
        );
        assert_eq!(
            default_findings.len(),
            1,
            "the default 0.4 floor admits a 0.7 same-domain pair: {default_findings:?}"
        );
        let raised_findings = detected_contradiction_findings(
            &pages,
            0.8,
            DEFAULT_CONTRADICTION_SIM_HIGH,
            CONTRADICTION_MAX_FINDINGS,
        );
        assert!(
            raised_findings.is_empty(),
            "a raised 0.8 floor must drop the 0.7 same-domain pair: {raised_findings:?}"
        );
    }

    /// An unrelated pair (cosine ≈ 0.2) is below the band, never flagged.
    #[test]
    fn band_scan_ignores_unrelated_pairs() {
        let pages = vec![
            band("concepts/a.md", vec![1.0, 0.0]),
            band("concepts/b.md", vec![0.2, 0.9798]),
        ];
        let findings = detected_contradiction_findings(
            &pages,
            DEFAULT_CONTRADICTION_SIM_LOW,
            DEFAULT_CONTRADICTION_SIM_HIGH,
            CONTRADICTION_MAX_FINDINGS,
        );
        assert!(
            findings.is_empty(),
            "unrelated pair not flagged: {findings:?}"
        );
    }

    /// Empty and single-page inputs produce nothing (no pair to compare).
    #[test]
    fn band_scan_handles_empty_and_single() {
        assert!(
            detected_contradiction_findings(
                &[],
                DEFAULT_CONTRADICTION_SIM_LOW,
                DEFAULT_CONTRADICTION_SIM_HIGH,
                CONTRADICTION_MAX_FINDINGS
            )
            .is_empty()
        );
        let one = vec![band("concepts/a.md", vec![1.0, 0.0])];
        assert!(
            detected_contradiction_findings(
                &one,
                DEFAULT_CONTRADICTION_SIM_LOW,
                DEFAULT_CONTRADICTION_SIM_HIGH,
                CONTRADICTION_MAX_FINDINGS
            )
            .is_empty()
        );
    }

    /// The findings cap is honoured: two in-band pairs, cap of 1 ⇒ one finding.
    #[test]
    fn band_scan_respects_the_findings_cap() {
        // Three unit vectors at 0°, 55°, 110°. Adjacent pairs differ by 55°
        // (cos 55° ≈ 0.57 — in band); the 0°/110° pair differs by 110°
        // (cos ≈ -0.34 — out of band). So exactly two candidate findings.
        let a = (0.0_f64).to_radians();
        let b = (55.0_f64).to_radians();
        let c = (110.0_f64).to_radians();
        let pages = vec![
            band("concepts/a.md", vec![a.cos() as f32, a.sin() as f32]),
            band("concepts/b.md", vec![b.cos() as f32, b.sin() as f32]),
            band("concepts/c.md", vec![c.cos() as f32, c.sin() as f32]),
        ];
        assert_eq!(
            detected_contradiction_findings(
                &pages,
                DEFAULT_CONTRADICTION_SIM_LOW,
                DEFAULT_CONTRADICTION_SIM_HIGH,
                CONTRADICTION_MAX_FINDINGS
            )
            .len(),
            2,
            "two adjacent pairs are in band"
        );
        assert_eq!(
            detected_contradiction_findings(
                &pages,
                DEFAULT_CONTRADICTION_SIM_LOW,
                DEFAULT_CONTRADICTION_SIM_HIGH,
                1
            )
            .len(),
            1,
            "a cap of 1 truncates the two candidate pairs"
        );
    }
}
