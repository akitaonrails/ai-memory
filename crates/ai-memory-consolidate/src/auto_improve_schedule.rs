//! Scheduled auto-improvement orchestration.
//!
//! The server-side scheduler (started by `ai-memory serve`) drives one
//! non-overlapping tick per configured interval; this module owns what a
//! tick *does*: seed per-scope watermarks at startup, claim newly
//! completed sessions (at-most-once per session), run
//! [`run_auto_improve_review`], stage the validated proposals, write the
//! human-reviewable sidecars, and auto-approve them through the wiki
//! mutation path unless the operator requires manual approval.
//!
//! Approval-gate semantics are deliberately identical to the manual
//! CLI/admin/MCP path: proposals are always staged first, and
//! `require_approval` only decides whether they are applied immediately
//! or left pending — see `docs/auto-improvement-loop.md`.

use std::sync::Arc;

use ai_memory_core::{
    ActorContext, AutoImproveProposalId, PagePath, ProjectId, SessionId, WorkspaceId,
};
use ai_memory_llm::{LlmProvider, LlmProviders, LlmWorkload};
use ai_memory_store::{
    ApproveAutoImproveProposalResult, AutoImproveProposalOperation, NewAutoImproveProposal,
    ReaderPool, SkippedProposal, StageAutoImproveRun, WriterHandle,
};
use ai_memory_wiki::Wiki;
use anyhow::Result;
use tracing::info;

use crate::{
    AutoImproveError, AutoImproveReport, AutoImproveReviewConfig, redacted_auto_improve_summary,
    run_auto_improve_review,
};

/// `ActorContext.agent` the scheduler stamps on proposals it auto-approves
/// (`decided_by_actor_json`). The profile harvester reads it to keep model
/// output nobody reviewed out of the cross-project profile (#1211).
pub const AUTO_IMPROVE_AUTO_APPROVE_AGENT: &str = "auto_improve_scheduler_auto_approve";

/// Settings for the scheduled auto-improvement loop, already mapped from
/// the host's configuration. Bundles the review config with the
/// scheduler-only knobs so the tick driver takes a single value.
#[derive(Debug, Clone)]
pub struct ScheduledAutoImproveSettings {
    /// Full review configuration (`[auto_improve]`).
    pub review: AutoImproveReviewConfig,
    /// When true, validated proposals stay pending for manual review
    /// instead of being auto-approved (`[auto_improve] require_approval`).
    pub require_approval: bool,
    /// Path prefixes whose proposals stay pending even with
    /// `require_approval` false; the rest are auto-approved
    /// (`[auto_improve] require_approval_prefixes`). Blank entries are
    /// ignored. The decision reads the stored target path, never the model's
    /// claim, and fails closed when the detail cannot be read.
    pub require_approval_prefixes: Vec<String>,
    /// Minimum session age before a completed session becomes a
    /// candidate (`[auto_improve.scheduler] min_session_age_secs`).
    pub min_session_age_secs: u64,
    /// Maximum sessions reviewed per scope per tick
    /// (`[auto_improve.scheduler] max_sessions_per_tick`).
    pub max_sessions_per_tick: usize,
    /// Cross-session ("experience") pass settings; `None` = disabled
    /// (`[auto_improve.experience]`, docs/experience.md).
    pub experience: Option<crate::ExperienceConfig>,
}

/// Seed the per-scope scheduler watermark for every known scope at
/// startup, so historical sessions are never auto-reviewed on upgrade.
/// Returns `(scopes, errors)`.
///
/// # Errors
/// Fails only when the scope list itself cannot be read; per-scope
/// state-init failures are logged and counted, not fatal.
pub async fn initialize_auto_improve_scheduler_scopes(
    reader: &ReaderPool,
    writer: &WriterHandle,
) -> Result<(usize, usize)> {
    let scopes = reader.list_all_scopes().await?;
    let total = scopes.len();
    let mut errors = 0usize;
    for scope in scopes {
        if let Err(e) = writer
            .ensure_auto_improve_scheduler_state(scope.workspace_id, scope.project_id)
            .await
        {
            errors += 1;
            tracing::warn!(
                workspace = %scope.workspace_name,
                project = %scope.project_name,
                error = %e,
                "auto-improve scheduler startup state init failed"
            );
        }
    }
    Ok((total, errors))
}

struct ScheduledAutoImproveOutcome {
    run_id: ai_memory_core::AutoImproveRunId,
    proposals: usize,
    approved: usize,
    pending: usize,
    conflicts: usize,
    /// Proposals the store declined to stage (something is already pending for
    /// the same target). This is the unattended path: nobody reads a response,
    /// so a drop that does not reach the log reaches nobody at all — a run that
    /// lost its Nth proposal would otherwise be indistinguishable from a clean
    /// run of N-1.
    skipped: Vec<SkippedProposal>,
}

/// Aggregate counters for one scheduler tick across every scope.
#[derive(Debug, Default)]
pub struct ScheduledAutoImproveTickOutcome {
    /// Total scopes considered this tick.
    pub scopes: usize,
    /// Scopes with at least one unclaimed candidate session.
    pub scopes_with_candidates: usize,
    /// Sessions whose review completed (staged or empty).
    pub reviewed: usize,
    /// Proposals that were reviewed but could not be staged, usually because
    /// another proposal is already pending for the same target.
    pub skipped: usize,
    /// Per-scope/per-session failures, logged and counted, not fatal.
    pub errors: usize,
    /// Sessions whose claim spent its last attempt this tick and is now parked.
    /// Counted separately from `errors` because it is the terminal state an
    /// operator has to act on, not just another retryable failure (#833).
    pub parked: usize,
    /// Cross-session ("experience") passes that ran this tick.
    pub experience_runs: usize,
    /// Redacted class/status summaries of this tick's review and experience
    /// failures, pushed in the same arms that log the `error_summary`
    /// warnings, so the warnings' content is observable without log capture
    /// (a callsite's cached `Interest` is process-wide and can be silenced by
    /// a sibling test under a single-process harness).
    pub failure_summaries: Vec<String>,
    /// The proposals behind `skipped`: everything the store declined to
    /// stage this tick. The per-session path warns about each of these; the
    /// typed copy lets the unattended path be asserted without log capture.
    pub skipped_proposals: Vec<SkippedProposal>,
}

struct ScheduledAutoImproveContext<'a> {
    reader: &'a ReaderPool,
    writer: &'a WriterHandle,
    wiki: &'a Wiki,
    llm: &'a Arc<dyn LlmProvider>,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    settings: &'a ScheduledAutoImproveSettings,
}

/// One scheduler tick: claim newly completed sessions in every scope
/// (at-most-once via the persisted watermark) and run the auto-improve
/// review + staging pipeline for each. Failures are logged and counted
/// in the outcome; they never abort the tick.
///
/// # Errors
/// Fails only when the scope list itself cannot be read.
pub async fn run_auto_improve_scheduler_tick(
    reader: &ReaderPool,
    writer: &WriterHandle,
    wiki: &Wiki,
    llms: &LlmProviders,
    settings: &ScheduledAutoImproveSettings,
) -> Result<ScheduledAutoImproveTickOutcome> {
    run_auto_improve_scheduler_tick_until(reader, writer, wiki, llms, settings, || false).await
}

/// Like [`run_auto_improve_scheduler_tick`], stopping cooperatively between
/// scopes and candidate sessions when `is_cancelled()` returns `true`.
///
/// # Errors
/// Fails only when the scope list itself cannot be read.
pub async fn run_auto_improve_scheduler_tick_until(
    reader: &ReaderPool,
    writer: &WriterHandle,
    wiki: &Wiki,
    llms: &LlmProviders,
    settings: &ScheduledAutoImproveSettings,
    is_cancelled: impl Fn() -> bool,
) -> Result<ScheduledAutoImproveTickOutcome> {
    let scopes = reader.list_all_scopes().await?;
    let mut outcome = ScheduledAutoImproveTickOutcome {
        scopes: scopes.len(),
        ..ScheduledAutoImproveTickOutcome::default()
    };

    for scope in scopes {
        if is_cancelled() {
            break;
        }
        if let Err(e) = writer
            .ensure_auto_improve_scheduler_state(scope.workspace_id, scope.project_id)
            .await
        {
            outcome.errors += 1;
            tracing::warn!(
                workspace = %scope.workspace_name,
                project = %scope.project_name,
                error = %e,
                "scheduled auto-improve state init failed"
            );
            continue;
        }

        // Cross-session ("experience") pass — cadence-gated per scope,
        // independent of whether this tick has per-session candidates.
        if let (Some(experience), Some(llm)) =
            (&settings.experience, llms.get(LlmWorkload::Experience))
        {
            let ctx = ScheduledAutoImproveContext {
                reader,
                writer,
                wiki,
                llm,
                workspace_id: scope.workspace_id,
                project_id: scope.project_id,
                settings,
            };
            match reader
                .experience_pass_due(scope.workspace_id, scope.project_id)
                .await
            {
                Ok((newer, _)) if newer >= experience.min_new_sessions => {
                    match run_scheduled_experience(&ctx, experience).await {
                        Ok(None) => {
                            tracing::debug!(
                                workspace = %scope.workspace_name,
                                project = %scope.project_name,
                                "experience pass skipped (too few session pages); \
                                 cadence anchor kept"
                            );
                        }
                        Ok(Some(run)) => {
                            outcome.experience_runs += 1;
                            outcome.skipped += run.skipped.len();
                            outcome
                                .skipped_proposals
                                .extend(run.skipped.iter().cloned());
                            if let Err(e) = writer
                                .mark_experience_pass_run(scope.workspace_id, scope.project_id)
                                .await
                            {
                                outcome.errors += 1;
                                tracing::warn!(
                                    workspace = %scope.workspace_name,
                                    project = %scope.project_name,
                                    error = %e,
                                    "experience pass mark failed"
                                );
                            }
                            info!(
                                workspace = %scope.workspace_name,
                                project = %scope.project_name,
                                new_sessions = newer,
                                run_id = %run.run_id,
                                proposals = run.proposals,
                                approved = run.approved,
                                pending = run.pending,
                                "experience pass completed"
                            );
                        }
                        Err(e) => {
                            outcome.errors += 1;
                            // Redacted summary only: the `Display` of this
                            // anyhow chain is transparent to the provider
                            // error and would print the response body.
                            let error_summary = redacted_scheduler_error_summary(&e);
                            outcome.failure_summaries.push(error_summary.clone());
                            tracing::warn!(
                                workspace = %scope.workspace_name,
                                project = %scope.project_name,
                                error_summary = %error_summary,
                                "experience pass failed"
                            );
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    outcome.errors += 1;
                    tracing::warn!(
                        workspace = %scope.workspace_name,
                        project = %scope.project_name,
                        error = %e,
                        "experience cadence probe failed"
                    );
                }
            }
        }
        if settings.max_sessions_per_tick == 0 {
            continue;
        }

        let Some(llm) = llms.get(LlmWorkload::AutoImprove) else {
            continue;
        };

        let candidates = match reader
            .auto_improve_candidate_sessions(
                scope.workspace_id,
                scope.project_id,
                settings.min_session_age_secs,
                settings.max_sessions_per_tick,
            )
            .await
        {
            Ok(candidates) => candidates,
            Err(e) => {
                outcome.errors += 1;
                tracing::warn!(
                    workspace = %scope.workspace_name,
                    project = %scope.project_name,
                    error = %e,
                    "scheduled auto-improve candidate query failed"
                );
                continue;
            }
        };
        let ctx = ScheduledAutoImproveContext {
            reader,
            writer,
            wiki,
            llm,
            workspace_id: scope.workspace_id,
            project_id: scope.project_id,
            settings,
        };

        if candidates.is_empty() {
            continue;
        }

        outcome.scopes_with_candidates += 1;
        for candidate in candidates {
            if is_cancelled() {
                break;
            }
            let claimed = match ctx
                .writer
                .claim_auto_improve_scheduler_session(
                    ctx.workspace_id,
                    ctx.project_id,
                    candidate.session_id,
                    candidate.ended_at,
                )
                .await
            {
                Ok(claimed) => claimed,
                Err(e) => {
                    outcome.errors += 1;
                    tracing::warn!(
                        workspace = %scope.workspace_name,
                        project = %scope.project_name,
                        session_id = %candidate.session_id,
                        error = %e,
                        "scheduled auto-improve claim failed"
                    );
                    continue;
                }
            };
            if !claimed {
                tracing::debug!(
                    workspace = %scope.workspace_name,
                    project = %scope.project_name,
                    session_id = %candidate.session_id,
                    "scheduled auto-improve candidate already claimed or reviewed"
                );
                continue;
            }
            match run_scheduled_auto_improve(&ctx, candidate.session_id).await {
                Ok(run) => {
                    outcome.reviewed += 1;
                    outcome.skipped += run.skipped.len();
                    outcome
                        .skipped_proposals
                        .extend(run.skipped.iter().cloned());
                    info!(
                        workspace = %scope.workspace_name,
                        project = %scope.project_name,
                        session_id = %candidate.session_id,
                        run_id = %run.run_id,
                        proposals = run.proposals,
                        approved = run.approved,
                        pending = run.pending,
                        conflicts = run.conflicts,
                        skipped = run.skipped.len(),
                        "scheduled auto-improve completed"
                    );
                    // The count above keeps every completed run comparable;
                    // this says WHICH proposal was lost and why, so the
                    // operator can act on it without querying the store.
                    for skipped in &run.skipped {
                        tracing::warn!(
                            workspace = %scope.workspace_name,
                            project = %scope.project_name,
                            session_id = %candidate.session_id,
                            run_id = %run.run_id,
                            target_path = %skipped.target_path,
                            reason = %skipped.reason,
                            "scheduled auto-improve proposal was not staged"
                        );
                    }
                }
                Err(e) => {
                    outcome.errors += 1;
                    // #833: the claim is this session's only in-flight marker and the
                    // candidate query excludes on it, so leaving it behind dropped the
                    // session from every future tick — silently, because the tick
                    // reports `errors=1` once and clean runs forever after. Release it
                    // so the next tick retries, and let the attempt counter park it
                    // once a deterministic failure has proved it will not recover.
                    // Redacted summary only: this exact string is persisted
                    // to the claim's `last_error` and logged — the `Display`
                    // of the anyhow chain would leak the provider body to
                    // both.
                    let error_summary = redacted_scheduler_error_summary(&e);
                    outcome.failure_summaries.push(error_summary.clone());
                    let attempts = match ctx
                        .writer
                        .record_auto_improve_claim_failure(
                            ctx.workspace_id,
                            ctx.project_id,
                            candidate.session_id,
                            &error_summary,
                        )
                        .await
                    {
                        Ok(attempts) => Some(attempts),
                        Err(release_err) => {
                            // The review already failed; a failed release is a second,
                            // separate fault and must not mask the first.
                            tracing::warn!(
                                workspace = %scope.workspace_name,
                                project = %scope.project_name,
                                session_id = %candidate.session_id,
                                error = %release_err,
                                "scheduled auto-improve claim release failed"
                            );
                            None
                        }
                    };
                    let parked = attempts
                        .is_some_and(|n| n >= ai_memory_store::AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS);
                    if parked {
                        outcome.parked += 1;
                    }
                    tracing::warn!(
                        workspace = %scope.workspace_name,
                        project = %scope.project_name,
                        session_id = %candidate.session_id,
                        error_summary = %error_summary,
                        attempts = attempts.unwrap_or(0),
                        parked,
                        "scheduled auto-improve failed"
                    );
                }
            }
        }
    }

    Ok(outcome)
}

/// Redacted one-line summary of a scheduler failure, for the persisted claim
/// `last_error` and the tick/experience log events.
///
/// `run_scheduled_auto_improve` and `run_scheduled_experience` convert the
/// typed [`AutoImproveError`] into `anyhow::Error` on the way out, and
/// `AutoImproveError::Llm` is transparent to `LlmError` — a provider 400
/// would otherwise persist its response body to the claim and print it in
/// the tick warnings. This is the scheduler's single redaction boundary:
/// classify by the typed chain, never by its `Display` or `Debug`. A typed
/// review error reuses [`redacted_auto_improve_summary`]; a bare
/// [`LlmError`] is summarized by its class and status; anything else gets a
/// generic class so an unrecognized cause cannot smuggle free text through.
#[must_use]
fn redacted_scheduler_error_summary(error: &anyhow::Error) -> String {
    for cause in error.chain() {
        if let Some(review_error) = cause.downcast_ref::<AutoImproveError>() {
            return redacted_auto_improve_summary(review_error);
        }
        if let Some(llm_error) = cause.downcast_ref::<ai_memory_llm::LlmError>() {
            return format!(
                "auto-improve failed: class={} status={}",
                llm_error.class(),
                llm_error
                    .http_status()
                    .map(|status| status.to_string())
                    .unwrap_or_else(|| "none".into())
            );
        }
    }
    "auto-improve failed: class=unrecognized status=none".to_string()
}

/// Decide whether one staged proposal is held by the configured prefixes,
/// reading the STORED target path (the row an operator can audit) rather
/// than the path the model claimed. Fails closed: a read error or a missing
/// row holds the proposal pending, and the warning carries the id and any store
/// error, never proposal content.
async fn held_by_require_approval_prefixes(
    reader: &ReaderPool,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    proposal_id: AutoImproveProposalId,
    prefixes: &[String],
) -> bool {
    match reader
        .auto_improve_proposal_detail(workspace_id, project_id, proposal_id)
        .await
    {
        Ok(Some(detail)) => ai_memory_core::auto_improve_requires_approval(
            false,
            prefixes,
            detail.summary.target_path.as_str(),
        ),
        Ok(None) => {
            tracing::warn!(
                %proposal_id,
                "auto-improve approval check found no stored proposal; holding it pending"
            );
            true
        }
        Err(e) => {
            tracing::warn!(
                %proposal_id,
                error = %e,
                "auto-improve approval check could not read the stored proposal; holding it pending"
            );
            true
        }
    }
}

async fn run_scheduled_auto_improve(
    ctx: &ScheduledAutoImproveContext<'_>,
    session_id: SessionId,
) -> Result<ScheduledAutoImproveOutcome> {
    let mut cfg = ctx.settings.review.clone();
    // Match stage_and_apply, which scrubs with ctx.wiki.sanitizer().
    cfg.sanitizer = ctx.wiki.sanitizer().clone();
    let report = run_auto_improve_review(
        ctx.reader,
        &**ctx.llm,
        ctx.workspace_id,
        ctx.project_id,
        session_id,
        cfg,
    )
    .await?;
    stage_and_apply(ctx, Some(session_id), &report, "scheduler").await
}

/// Run one cross-session ("experience") review and stage it through the
/// identical proposal path. `docs/experience.md`.
async fn run_scheduled_experience(
    ctx: &ScheduledAutoImproveContext<'_>,
    experience: &crate::ExperienceConfig,
) -> Result<Option<ScheduledAutoImproveOutcome>> {
    let mut cfg = ctx.settings.review.clone();
    // Match stage_and_apply, which scrubs with ctx.wiki.sanitizer().
    cfg.sanitizer = ctx.wiki.sanitizer().clone();
    let report = crate::run_experience_review(
        ctx.reader,
        &**ctx.llm,
        ctx.workspace_id,
        ctx.project_id,
        cfg,
        experience,
    )
    .await?;
    // A preflight skip (enough ENDED sessions but too few summary
    // pages — consolidation lag, purges) must not stage an empty run or
    // burn the cadence window (post-audit finding): report it as
    // not-run so the anchor stays put and the next tick retries.
    if report.provider == "none" {
        return Ok(None);
    }
    stage_and_apply(ctx, None, &report, "experience-scheduler")
        .await
        .map(Some)
}

/// Stage a report's proposals and (unless approval is required) apply
/// them — the shared tail of both the per-session and the experience
/// scheduler paths, so their behaviour cannot drift.
async fn stage_and_apply(
    ctx: &ScheduledAutoImproveContext<'_>,
    session_id: Option<SessionId>,
    report: &AutoImproveReport,
    trigger: &str,
) -> Result<ScheduledAutoImproveOutcome> {
    let cfg = ctx.settings.review.clone();
    let proposals =
        scheduled_auto_improve_new_proposals(ctx.reader, ctx.workspace_id, ctx.project_id, report)
            .await?;
    let staged = ctx
        .writer
        .stage_auto_improve_run_for_owner(
            StageAutoImproveRun {
                sanitizer: ctx.wiki.sanitizer().clone(),
                workspace_id: ctx.workspace_id,
                project_id: ctx.project_id,
                session_id,
                provider: Some(report.provider.clone()),
                model: Some(report.model.clone()),
                summary: Some(report.summary.clone()),
                warnings_json: serde_json::to_value(&report.warnings)
                    .unwrap_or_else(|_| serde_json::json!([])),
                rejected_candidates_json: serde_json::to_value(&report.rejected_candidates)
                    .unwrap_or_else(|_| serde_json::json!([])),
                config_json: serde_json::json!({
                    "trigger": trigger,
                    "min_observations": cfg.min_observations,
                    "min_session_duration_secs": cfg.min_session_duration_secs,
                    "min_confidence": cfg.min_confidence,
                    "max_input_tokens": cfg.max_input_tokens,
                    "max_proposals_per_run": cfg.max_proposals_per_run,
                    "include_raw_fallback": cfg.include_raw_fallback,
                    "max_patchable_pages": cfg.max_patchable_pages,
                    "max_patchable_body_chars": cfg.max_patchable_body_chars,
                    "max_edits_per_proposal": cfg.max_edits_per_proposal,
                    "max_edit_content_chars": cfg.max_edit_content_chars,
                    "max_changed_chars_per_proposal": cfg.max_changed_chars_per_proposal,
                    "max_patch_edits_per_run": cfg.max_patch_edits_per_run,
                    "max_rejection_context": cfg.max_rejection_context,
                    "rejection_context_days": cfg.rejection_context_days,
                    "max_final_body_chars": cfg.max_final_body_chars,
                    "max_rule_page_tokens": cfg.max_rule_page_tokens,
                    "max_procedure_page_tokens": cfg.max_procedure_page_tokens,
                    "eval": cfg.eval,
                    "eval_results": report.eval_results(),
                    "require_approval": ctx.settings.require_approval,
                    "require_approval_prefixes": ctx.settings.require_approval_prefixes,
                }),
                proposal_actor: ActorContext {
                    agent: Some(cfg.proposal_actor.clone()),
                    ..ActorContext::default()
                },
                proposals,
            },
            None,
        )
        .await?;
    for id in &staged.proposal_ids {
        ctx.wiki
            .write_auto_improve_sidecar(ctx.workspace_id, ctx.project_id, *id)
            .await?;
    }

    let mut approved = 0usize;
    let mut pending = 0usize;
    let mut conflicts = 0usize;
    // The prefixes only matter when the global switch is off; when it is on,
    // every proposal is held without a store read (unchanged behaviour).
    let prefix_hold = !ctx.settings.require_approval
        && ai_memory_core::auto_improve_prefixes_active(&ctx.settings.require_approval_prefixes);
    for proposal_id in &staged.proposal_ids {
        if ctx.settings.require_approval {
            pending += 1;
            continue;
        }
        if prefix_hold
            && held_by_require_approval_prefixes(
                ctx.reader,
                ctx.workspace_id,
                ctx.project_id,
                *proposal_id,
                &ctx.settings.require_approval_prefixes,
            )
            .await
        {
            pending += 1;
            continue;
        }
        match ctx
            .wiki
            .approve_auto_improve_proposal(
                ctx.workspace_id,
                ctx.project_id,
                *proposal_id,
                ActorContext {
                    agent: Some(AUTO_IMPROVE_AUTO_APPROVE_AGENT.into()),
                    ..ActorContext::default()
                },
                None,
                Some(ai_memory_wiki::AdmissionContext {
                    op: ai_memory_wiki::AdmissionOp::WritePage,
                    ..ai_memory_wiki::AdmissionContext::default()
                }),
            )
            .await?
        {
            ApproveAutoImproveProposalResult::Approved { .. } => approved += 1,
            ApproveAutoImproveProposalResult::Conflict => conflicts += 1,
        }
    }

    Ok(ScheduledAutoImproveOutcome {
        run_id: staged.run_id,
        proposals: staged.proposal_ids.len(),
        approved,
        pending,
        conflicts,
        skipped: staged.skipped,
    })
}

async fn scheduled_auto_improve_new_proposals(
    reader: &ReaderPool,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    report: &AutoImproveReport,
) -> Result<Vec<NewAutoImproveProposal>> {
    let mut proposals = Vec::with_capacity(report.proposals.len());
    for p in &report.proposals {
        let path = PagePath::new(p.path.clone())?;
        let target_exists = reader
            .page_body_by_ids(workspace_id, project_id, path.as_str())
            .await?
            .is_some();
        let operation = if p.edit_mode == "patch"
            || (target_exists && path.as_str() == "_slots/current-focus.md")
        {
            AutoImproveProposalOperation::Update
        } else {
            AutoImproveProposalOperation::Create
        };
        let expected_base_body_sha256 = p
            .expected_base_body_sha256
            .as_deref()
            .map(hex_to_sha256)
            .transpose()
            .map_err(|e| anyhow::anyhow!("invalid expected_base_body_sha256: {e}"))?;
        proposals.push(NewAutoImproveProposal {
            operation,
            target_path: path,
            kind: p.kind.clone(),
            title: p.title.clone(),
            confidence: f64::from(p.confidence),
            rationale: p.rationale.clone(),
            evidence_json: report.proposal_evidence_json(p)?,
            body_markdown: p.body_markdown.clone(),
            artifact_sha256: None,
            edit_mode: Some(p.edit_mode.clone()),
            patch_json: serde_json::to_value(&p.edits).ok(),
            expected_base_body_sha256,
        });
    }
    Ok(proposals)
}

fn hex_to_sha256(hex: &str) -> Result<[u8; 32], String> {
    if hex.len() != 64 {
        return Err("expected 64 hex chars".into());
    }
    let mut out = [0_u8; 32];
    for (idx, chunk) in hex.as_bytes().chunks_exact(2).enumerate() {
        let s = std::str::from_utf8(chunk).map_err(|e| e.to_string())?;
        out[idx] = u8::from_str_radix(s, 16).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_memory_core::{
        AgentKind, NewObservation, NewSession, ObservationKind, Sanitized, Sanitizer,
    };
    use ai_memory_llm::{ChatRequest, ChatResponse, LlmError, LlmResult};
    use ai_memory_store::Store;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    struct PanicLlm;

    impl LlmProvider for PanicLlm {
        fn name(&self) -> &'static str {
            "panic"
        }

        fn model(&self) -> &str {
            "panic"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { panic!("preflight-skipped scheduler test must not call LLM") })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { panic!("preflight-skipped scheduler test must not call LLM") })
        }
    }

    #[tokio::test]
    async fn input_budget_skip_is_staged_once_without_a_provider_retry() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "budget", None)
            .await
            .unwrap();
        initialize_auto_improve_scheduler_scopes(&store.reader, &store.writer)
            .await
            .unwrap();
        let session_id = seed_reviewable_session(&store, ws, proj).await;
        let llms = LlmProviders {
            default: Some(Arc::new(PanicLlm)),
            ..Default::default()
        };
        let settings = ScheduledAutoImproveSettings {
            review: AutoImproveReviewConfig {
                min_observations: 3,
                min_session_duration_secs: 0,
                max_input_tokens: 1_000,
                ..AutoImproveReviewConfig::default()
            },
            require_approval: true,
            require_approval_prefixes: Vec::new(),
            min_session_age_secs: 0,
            max_sessions_per_tick: 10,
            experience: None,
        };
        let first =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();
        assert_eq!(first.reviewed, 1);
        assert_eq!(first.errors, 0);
        let second =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();
        assert_eq!(
            second.reviewed, 0,
            "a budget skip advances past the session"
        );
        assert_eq!(second.errors, 0);
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        let (provider, summary, rejected): (String, String, String) = conn
            .query_row(
                "SELECT provider, summary, rejected_candidates_json FROM auto_improve_runs \
             WHERE session_id = ?1",
                [session_id.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(provider, "none");
        assert_eq!(summary, "session skipped by input budget");
        let rejected: serde_json::Value = serde_json::from_str(&rejected).unwrap();
        assert!(
            rejected
                .as_array()
                .unwrap()
                .iter()
                .any(|candidate| { candidate["reason"] == "input_budget_too_small" })
        );
    }

    /// A provider that rejects the scheduled review with a private body:
    /// the claim's persisted `last_error` and the tick warnings must carry
    /// class/status only, never the body.
    struct SchedulerSentinelLlm {
        calls: Arc<AtomicUsize>,
    }

    impl LlmProvider for SchedulerSentinelLlm {
        fn name(&self) -> &'static str {
            "scheduler-sentinel"
        }

        fn model(&self) -> &str {
            "sentinel-model"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Err(LlmError::Provider {
                    status: 400,
                    body: "SENTINEL_PRIVATE_BODY".into(),
                    retry_after: None,
                })
            })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let calls = Arc::clone(&self.calls);
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(LlmError::Provider {
                    status: 400,
                    body: "SENTINEL_PRIVATE_BODY".into(),
                    retry_after: None,
                })
            })
        }
    }

    /// Cross-session fake that fails the experience review with a private
    /// body: the experience warnings must carry class/status only.
    struct ExperienceSentinelLlm;

    impl LlmProvider for ExperienceSentinelLlm {
        fn name(&self) -> &'static str {
            "experience-sentinel"
        }

        fn model(&self) -> &str {
            "sentinel-model"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Ok(ChatResponse {
                    text: "unused".into(),
                    usage: None,
                    model: "sentinel-model".into(),
                })
            })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Err(LlmError::Provider {
                    status: 400,
                    body: "SENTINEL_PRIVATE_BODY".into(),
                    retry_after: None,
                })
            })
        }
    }

    /// Read the persisted claim row directly. A retryable claim is not
    /// parked, so the typed parked-claims listing never sees it — the only
    /// way to assert what a single retryable failure persisted.
    fn claim_row(
        db_path: &std::path::Path,
        ws: WorkspaceId,
        proj: ProjectId,
        session: SessionId,
    ) -> (String, u32) {
        let conn = rusqlite::Connection::open(db_path).unwrap();
        conn.query_row(
            "SELECT last_error, attempts FROM auto_improve_scheduler_claims \
             WHERE workspace_id = ?1 AND project_id = ?2 AND session_id = ?3",
            rusqlite::params![ws.as_bytes(), proj.as_bytes(), session.as_bytes()],
            |row| {
                let last_error: Option<String> = row.get(0)?;
                Ok((last_error.unwrap(), row.get(1)?))
            },
        )
        .expect("the claim row must exist after a failed review")
    }

    /// A retryable provider failure must persist only the redacted
    /// class/status summary to the claim's `last_error` on every attempt,
    /// keep the existing attempts/park policy, and leave a fresh store
    /// handle (process restart) unable to find the body in the DB.
    #[tokio::test]
    async fn scheduled_retryable_failure_persists_only_class_status_summary() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(ws, "retry-sentinel", None)
            .await
            .unwrap();
        initialize_auto_improve_scheduler_scopes(&store.reader, &store.writer)
            .await
            .unwrap();
        let session_id = seed_reviewable_session(&store, ws, project).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let llm: Arc<dyn LlmProvider> = Arc::new(SchedulerSentinelLlm {
            calls: Arc::clone(&calls),
        });
        let llms = LlmProviders {
            default: Some(Arc::new(PanicLlm)),
            overrides: [(LlmWorkload::AutoImprove, llm)].into(),
        };
        let settings = ScheduledAutoImproveSettings {
            review: AutoImproveReviewConfig {
                min_observations: 3,
                min_session_duration_secs: 0,
                ..AutoImproveReviewConfig::default()
            },
            require_approval: true,
            require_approval_prefixes: Vec::new(),
            min_session_age_secs: 0,
            max_sessions_per_tick: 10,
            experience: None,
        };

        let expected = "auto-improve failed: class=provider status=400";

        // The failure warning is asserted from the typed tick outcome
        // (`failure_summaries`, pushed in the same arm that logs the
        // `error_summary` warning) rather than a capturing subscriber: a
        // callsite's cached `Interest` is computed process-wide by whichever
        // thread first executes it, and under a single-process harness a
        // sibling test can register these `warn!` callsites with no
        // subscriber installed, silencing them for this test.

        // Attempt 1: retryable provider 400 → the claim records the attempt
        // (not parked). The persisted column carries only class/status.
        let first =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();
        assert_eq!(first.errors, 1, "the retryable failure must be reported");
        assert_eq!(
            first.parked, 0,
            "a retryable failure must not park the claim"
        );
        let (last_error, attempts) = claim_row(store.db_path(), ws, project, session_id);
        assert_eq!(attempts, 1);
        assert_eq!(
            last_error, expected,
            "the persisted last_error must be the redacted summary"
        );
        assert!(!last_error.contains("SENTINEL_PRIVATE_BODY"));

        // Attempt 2: the claim re-arms and each attempt writes only the safe
        // summary.
        let second =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();
        assert_eq!(second.errors, 1);
        assert_eq!(second.parked, 0);
        let (last_error, attempts) = claim_row(store.db_path(), ws, project, session_id);
        assert_eq!(attempts, 2);
        assert_eq!(last_error, expected);

        // Attempt 3 exhausts the budget: the claim parks and stops being a
        // candidate — the policy is unchanged by the redaction.
        let third =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();
        assert_eq!(third.errors, 1);
        assert_eq!(third.parked, 1, "the third attempt must park the claim");
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        let fourth =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();
        assert_eq!(fourth.errors, 0, "a parked claim must not be retried");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "the parked claim must not call the LLM"
        );

        // No warning may carry the body; the class/status label must stay
        // diagnosable. Every failing tick reported exactly one summary.
        for (tick, outcome) in [(1, &first), (2, &second), (3, &third)] {
            assert_eq!(
                outcome.failure_summaries,
                [expected],
                "tick {tick} must warn with class/status only"
            );
            assert!(
                !outcome.failure_summaries[0].contains("SENTINEL_PRIVATE_BODY"),
                "no provider body may reach the scheduler log: {}",
                outcome.failure_summaries[0]
            );
        }

        // Crash contract: a process death right after the write (before the
        // warning) leaves only the redacted value. A fresh handle on the
        // same DB file finds class/status, never the body.
        drop(wiki);
        drop(store);
        let restarted = Store::open(tmp.path()).unwrap();
        let (last_error, attempts) = claim_row(restarted.db_path(), ws, project, session_id);
        assert_eq!((attempts, last_error.as_str()), (3, expected));
        let parked = restarted
            .reader
            .auto_improve_parked_claims(ws, project)
            .await
            .unwrap();
        assert_eq!(parked.len(), 1);
        assert_eq!(parked[0].last_error.as_deref(), Some(expected));
    }

    /// An experience pass failure must warn with the redacted class/status
    /// and never the provider body. The warning's content is asserted from
    /// the typed tick outcome (`failure_summaries`, pushed in the same arm
    /// that logs the `error_summary` warning) rather than a capturing
    /// subscriber: a callsite's cached `Interest` is computed process-wide by
    /// whichever thread first executes it, and under a single-process harness
    /// a sibling test can register the `warn!` callsite with no subscriber
    /// installed, silencing it for this test.
    #[tokio::test]
    async fn experience_pass_failure_warns_class_status_not_body() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone())
            .unwrap()
            .with_store_reader(store.reader.clone());
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(ws, "experience-sentinel", None)
            .await
            .unwrap();
        assert_eq!(
            initialize_auto_improve_scheduler_scopes(&store.reader, &store.writer)
                .await
                .unwrap(),
            (1, 0)
        );

        // Three completed sessions AFTER init, each with a summary page —
        // the cadence gate is due (same fixture as the cadence-gating test).
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        for _ in 0..3 {
            let session_id = SessionId::new();
            store
                .writer
                .begin_session(ai_memory_core::NewSession {
                    occurred_at: None,
                    id: session_id,
                    workspace_id: ws,
                    project_id: project,
                    agent_kind: ai_memory_core::AgentKind::OpenCode,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
            store.writer.end_session(session_id, None).await.unwrap();
            wiki.write_page(ai_memory_wiki::WritePageRequest {
                workspace_id: ws,
                project_id: project,
                path: PagePath::new(format!("sessions/{session_id}.md")).unwrap(),
                frontmatter: serde_json::json!({"title": "session"}),
                body: "tag main then deploy; restart stack".into(),
                tier: ai_memory_core::Tier::Episodic,
                pinned: false,
                title: None,
                admission_ctx: None,
                author_id: None,
                actor: ActorContext::anonymous(),
                evidence: Vec::new(),
                trust_class: None,
            })
            .await
            .unwrap();
        }

        let settings = ScheduledAutoImproveSettings {
            review: AutoImproveReviewConfig::default(),
            require_approval: true,
            require_approval_prefixes: Vec::new(),
            min_session_age_secs: 0,
            max_sessions_per_tick: 0,
            experience: Some(crate::ExperienceConfig {
                sessions: 10,
                min_new_sessions: 3,
                ..crate::ExperienceConfig::default()
            }),
        };
        let llms = LlmProviders {
            default: Some(Arc::new(PanicLlm)),
            overrides: [(
                LlmWorkload::Experience,
                Arc::new(ExperienceSentinelLlm) as Arc<dyn LlmProvider>,
            )]
            .into(),
        };

        let outcome =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();

        assert_eq!(outcome.experience_runs, 0, "{outcome:?}");
        assert_eq!(outcome.scopes_with_candidates, 0, "{outcome:?}");
        assert_eq!(outcome.reviewed, 0, "{outcome:?}");
        assert_eq!(
            outcome.errors, 1,
            "the experience failure must be reported once: {outcome:?}"
        );
        assert_eq!(
            outcome.failure_summaries,
            ["auto-improve failed: class=provider status=400"],
            "the failure warning must carry class/status only"
        );
        assert!(
            !outcome.failure_summaries[0].contains("SENTINEL_PRIVATE_BODY"),
            "no provider body may reach the experience log: {}",
            outcome.failure_summaries[0]
        );
    }

    /// The scheduler redaction boundary classifies by the typed chain: a
    /// typed review error reuses the redacted summary, a bare `LlmError`
    /// keeps the same shape, and an unrecognized cause (including a non-LLM
    /// one whose `Display` carries the sentinel) gets a generic safe class
    /// with no free text.
    #[test]
    fn redacted_scheduler_error_summary_classifies_the_typed_chain() {
        let provider_400 = anyhow::Error::new(AutoImproveError::Llm(LlmError::Provider {
            status: 400,
            body: "SENTINEL_PRIVATE_BODY".into(),
            retry_after: None,
        }));
        assert_eq!(
            redacted_scheduler_error_summary(&provider_400),
            "auto-improve failed: class=provider status=400"
        );

        // The same failure without the typed wrapper: identical shape.
        let bare = anyhow::Error::new(LlmError::Provider {
            status: 400,
            body: "SENTINEL_PRIVATE_BODY".into(),
            retry_after: None,
        });
        assert_eq!(
            redacted_scheduler_error_summary(&bare),
            redacted_scheduler_error_summary(&provider_400)
        );

        // Non-LLM control: a string-only chain whose `Display` carries the
        // sentinel must not leak it.
        let opaque = anyhow::anyhow!("store blip with SENTINEL_PRIVATE_BODY details");
        assert_eq!(
            redacted_scheduler_error_summary(&opaque),
            "auto-improve failed: class=unrecognized status=none"
        );

        // A non-LLM typed variant keeps its fixed label and `none` status.
        let missing = anyhow::Error::new(AutoImproveError::SessionNotFound(SessionId::new()));
        assert_eq!(
            redacted_scheduler_error_summary(&missing),
            "auto-improve failed: class=session-not-found status=none"
        );
    }

    /// A provider that counts every structured call and answers with a valid
    /// empty review: the scheduler's observable effect is the call count.
    struct CountingLlm {
        calls: Arc<AtomicUsize>,
    }

    impl LlmProvider for CountingLlm {
        fn name(&self) -> &'static str {
            "counting"
        }

        fn model(&self) -> &str {
            "counting-model"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Ok(ChatResponse {
                    text: "unused".into(),
                    usage: None,
                    model: "counting-model".into(),
                })
            })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let calls = Arc::clone(&self.calls);
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(serde_json::json!({
                    "summary": "nothing durable",
                    "proposals": [],
                    "rejected_candidates": []
                }))
            })
        }
    }

    /// The sweep must not queue an LLM review: with one sweep-closed session
    /// and one normally ended session in the same project, a real tick calls
    /// the LLM exactly once — for the real `SessionEnd`.
    #[tokio::test]
    async fn abandoned_sweep_closed_session_is_not_reviewed_by_the_scheduler_tick() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(ws, "sweep-tick", None)
            .await
            .unwrap();
        initialize_auto_improve_scheduler_scopes(&store.reader, &store.writer)
            .await
            .unwrap();

        let now = jiff::Timestamp::now().as_microsecond();

        // Stale session the sweep is about to close.
        let swept = seed_swept_session(&store, ws, project, now).await;

        // Normally ended session, same project.
        let control = seed_reviewable_session(&store, ws, project).await;

        let calls = Arc::new(AtomicUsize::new(0));
        let llm: Arc<dyn LlmProvider> = Arc::new(CountingLlm {
            calls: Arc::clone(&calls),
        });
        let llms = LlmProviders {
            default: Some(Arc::new(PanicLlm)),
            overrides: [(LlmWorkload::AutoImprove, llm)].into(),
        };
        let settings = ScheduledAutoImproveSettings {
            review: AutoImproveReviewConfig {
                min_observations: 3,
                min_session_duration_secs: 0,
                ..AutoImproveReviewConfig::default()
            },
            require_approval: true,
            require_approval_prefixes: Vec::new(),
            min_session_age_secs: 0,
            max_sessions_per_tick: 10,
            experience: None,
        };

        let outcome =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();
        assert_eq!(outcome.scopes_with_candidates, 1);
        assert_eq!(outcome.reviewed, 1, "only the real end was reviewed");
        assert_eq!(outcome.errors, 0);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "exactly one LLM call: the real SessionEnd, never the sweep-closed session"
        );

        // The sweep-closed session stays parked, and its claim carries the
        // sweep's marker — not a review failure.
        let (last_error, attempts) = claim_row(store.db_path(), ws, project, swept);
        assert_eq!(attempts, ai_memory_store::AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS);
        assert_eq!(
            last_error,
            ai_memory_store::ABANDONED_SWEEP_CLAIM_ERROR,
            "the claim must mark the sweep, not a review failure"
        );

        // The control session actually got a review.
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        let runs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM auto_improve_runs WHERE session_id = ?1",
                rusqlite::params![control.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(runs, 1, "the real end must have a persisted review run");
    }

    /// Reorg moves a sweep-closed session out of the project that the
    /// hollow-project sweep is about to delete. The sweep's parked claim is
    /// keyed to the session's project: left behind, it would cascade away
    /// with the deleted project and the parked session would become
    /// reviewable again in its new scope. The claim must move with the
    /// session and keep the scheduler out of it.
    #[tokio::test]
    async fn abandoned_sweep_session_moved_by_reorg_is_not_reviewed() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(ws, "sweep-tick", None)
            .await
            .unwrap();
        // The destination must exist before the scheduler scopes are
        // initialized: the state seed parks its watermark at the newest
        // already-ended session (none yet), exactly like a scope created at
        // startup.
        let destination = store
            .writer
            .get_or_create_project(ws, "destination", None)
            .await
            .unwrap();
        initialize_auto_improve_scheduler_scopes(&store.reader, &store.writer)
            .await
            .unwrap();

        let now = jiff::Timestamp::now().as_microsecond();
        // Stale session the sweep is about to close.
        let swept = seed_swept_session(&store, ws, project, now).await;

        // Age the source past the hollow sweep's minimum, move the session
        // out and delete the emptied project — the sequence that used to
        // cascade the parked claim away with the project.
        {
            let conn = rusqlite::Connection::open(store.db_path()).unwrap();
            conn.execute(
                "UPDATE projects SET created_at = ?1 WHERE id = ?2",
                rusqlite::params![now - 10 * 24 * 3_600 * 1_000_000, project.as_bytes()],
            )
            .unwrap();
        }
        store
            .writer
            .reorg_sessions(ws, vec![(swept, destination)])
            .await
            .unwrap();
        let deleted = store.writer.sweep_hollow_projects(7).await.unwrap();
        assert!(
            deleted.iter().any(|name| name == "sweep-tick"),
            "the emptied source project must be deleted"
        );

        // A normally ended session in the destination: the one real review.
        let control = seed_reviewable_session(&store, ws, destination).await;

        let calls = Arc::new(AtomicUsize::new(0));
        let llm: Arc<dyn LlmProvider> = Arc::new(CountingLlm {
            calls: Arc::clone(&calls),
        });
        let llms = LlmProviders {
            default: Some(Arc::new(PanicLlm)),
            overrides: [(LlmWorkload::AutoImprove, llm)].into(),
        };
        let settings = ScheduledAutoImproveSettings {
            review: AutoImproveReviewConfig {
                min_observations: 3,
                min_session_duration_secs: 0,
                ..AutoImproveReviewConfig::default()
            },
            require_approval: true,
            require_approval_prefixes: Vec::new(),
            min_session_age_secs: 0,
            max_sessions_per_tick: 10,
            experience: None,
        };

        let outcome =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();
        assert_eq!(outcome.scopes_with_candidates, 1);
        assert_eq!(outcome.reviewed, 1, "only the real end was reviewed");
        assert_eq!(outcome.errors, 0);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "exactly one LLM call: the real end, never the sweep-closed session the reorg moved"
        );

        // The moved session's claim followed it to the destination and still
        // carries the sweep's marker — not a review failure.
        let (last_error, attempts) = claim_row(store.db_path(), ws, destination, swept);
        assert_eq!(attempts, ai_memory_store::AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS);
        assert_eq!(
            last_error,
            ai_memory_store::ABANDONED_SWEEP_CLAIM_ERROR,
            "the claim must mark the sweep, not a review failure"
        );

        // The control session actually got a review.
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        let runs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM auto_improve_runs WHERE session_id = ?1",
                rusqlite::params![control.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(runs, 1, "the real end must have a persisted review run");
    }

    #[tokio::test]
    async fn auto_improve_scheduler_startup_init_preserves_first_interval_sessions() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let first_project = store
            .writer
            .get_or_create_project(ws, "first", None)
            .await
            .unwrap();
        let second_project = store
            .writer
            .get_or_create_project(ws, "second", None)
            .await
            .unwrap();

        for project_id in [first_project, second_project] {
            let before_startup_init = SessionId::new();
            store
                .writer
                .begin_session(NewSession {
                    occurred_at: None,
                    id: before_startup_init,
                    workspace_id: ws,
                    project_id,
                    agent_kind: AgentKind::OpenCode,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
            store
                .writer
                .end_session(before_startup_init, None)
                .await
                .unwrap();
        }

        assert_eq!(
            initialize_auto_improve_scheduler_scopes(&store.reader, &store.writer)
                .await
                .unwrap(),
            (2, 0)
        );

        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        let mut first_interval_sessions = Vec::new();
        for project_id in [first_project, second_project] {
            let session_id = SessionId::new();
            store
                .writer
                .begin_session(NewSession {
                    occurred_at: None,
                    id: session_id,
                    workspace_id: ws,
                    project_id,
                    agent_kind: AgentKind::OpenCode,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
            store.writer.end_session(session_id, None).await.unwrap();
            first_interval_sessions.push((project_id, session_id));
        }

        let settings = ScheduledAutoImproveSettings {
            review: AutoImproveReviewConfig::default(),
            require_approval: false,
            require_approval_prefixes: Vec::new(),
            min_session_age_secs: 0,
            max_sessions_per_tick: 10,
            experience: None,
        };
        let llms = LlmProviders {
            default: Some(Arc::new(PanicLlm)),
            ..Default::default()
        };
        let outcome =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();

        assert_eq!(outcome.scopes, 2);
        assert_eq!(outcome.scopes_with_candidates, 2);
        assert_eq!(outcome.reviewed, 4);
        assert_eq!(outcome.skipped, 0);
        assert_eq!(outcome.errors, 0);

        for (project_id, session_id) in first_interval_sessions {
            let candidates = store
                .reader
                .auto_improve_candidate_sessions(ws, project_id, 0, 10)
                .await
                .unwrap();
            assert!(
                candidates.iter().all(|c| c.session_id != session_id),
                "first-interval session should have been reviewed or claimed"
            );
        }
    }

    /// Cross-session fake: proposes one procedure citing two sessions.
    struct ExperienceLlm;

    impl LlmProvider for ExperienceLlm {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn model(&self) -> &str {
            "fake-experience"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Ok(ChatResponse {
                    text: "unused".into(),
                    usage: None,
                    model: "fake-experience".into(),
                })
            })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Ok(serde_json::json!({
                    "summary": "a workflow repeats across sessions",
                    "proposals": [{
                        "operation": "create_or_update",
                        "path": "procedures/cross-session-release.md",
                        "title": "Cross-Session Release Workflow",
                        "kind": "procedure",
                        "confidence": 0.9,
                        "rationale": "Two sessions independently ran the same release steps.",
                        "evidence": [{"page": "sessions/a.md", "quote": "tag main then deploy"}],
                        "body_markdown": "# Cross-Session Release Workflow\n\nTag main, then deploy."
                    }],
                    "rejected_candidates": []
                }))
            })
        }
    }

    /// End to end through the scheduler: the experience pass runs only
    /// when its cadence says enough NEW sessions completed, stages its
    /// proposal through the identical pending path, and the cadence
    /// anchor advances so the next tick is a no-op (docs/experience.md).
    #[tokio::test]
    async fn experience_pass_is_cadence_gated_and_stages_pending() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone())
            .unwrap()
            .with_store_reader(store.reader.clone());
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(ws, "scratch", None)
            .await
            .unwrap();
        assert_eq!(
            initialize_auto_improve_scheduler_scopes(&store.reader, &store.writer)
                .await
                .unwrap(),
            (1, 0)
        );

        // Three completed sessions AFTER init, each with a summary page.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        for _ in 0..3 {
            let session_id = SessionId::new();
            store
                .writer
                .begin_session(ai_memory_core::NewSession {
                    occurred_at: None,
                    id: session_id,
                    workspace_id: ws,
                    project_id: project,
                    agent_kind: ai_memory_core::AgentKind::OpenCode,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
            store.writer.end_session(session_id, None).await.unwrap();
            wiki.write_page(ai_memory_wiki::WritePageRequest {
                workspace_id: ws,
                project_id: project,
                path: PagePath::new(format!("sessions/{session_id}.md")).unwrap(),
                frontmatter: serde_json::json!({"title": "session"}),
                body: "tag main then deploy; restart stack".into(),
                tier: ai_memory_core::Tier::Episodic,
                pinned: false,
                title: None,
                admission_ctx: None,
                author_id: None,
                actor: ActorContext::anonymous(),
                evidence: Vec::new(),
                trust_class: None,
            })
            .await
            .unwrap();
        }

        let settings = ScheduledAutoImproveSettings {
            review: AutoImproveReviewConfig::default(),
            require_approval: true,
            require_approval_prefixes: Vec::new(),
            min_session_age_secs: 0,
            // Only the experience provider is configured.
            max_sessions_per_tick: 10,
            experience: Some(crate::ExperienceConfig {
                sessions: 10,
                min_new_sessions: 3,
                ..crate::ExperienceConfig::default()
            }),
        };
        let disabled = run_auto_improve_scheduler_tick(
            &store.reader,
            &store.writer,
            &wiki,
            &LlmProviders::default(),
            &settings,
        )
        .await
        .unwrap();
        assert_eq!(disabled.experience_runs, 0);
        assert_eq!(disabled.reviewed, 0);

        let llms = LlmProviders {
            overrides: [(
                LlmWorkload::Experience,
                Arc::new(ExperienceLlm) as Arc<dyn LlmProvider>,
            )]
            .into(),
            ..Default::default()
        };
        let mut tiny_budget = settings.clone();
        tiny_budget.review.max_input_tokens = 128;
        let skipped = run_auto_improve_scheduler_tick(
            &store.reader,
            &store.writer,
            &wiki,
            &LlmProviders {
                overrides: [(
                    LlmWorkload::Experience,
                    Arc::new(PanicLlm) as Arc<dyn LlmProvider>,
                )]
                .into(),
                ..Default::default()
            },
            &tiny_budget,
        )
        .await
        .unwrap();
        assert_eq!(skipped.experience_runs, 0, "{skipped:?}");
        assert_eq!(skipped.errors, 0, "{skipped:?}");
        assert!(
            store
                .reader
                .list_auto_improve_proposals(ws, project, None, 10)
                .await
                .unwrap()
                .is_empty(),
            "an input-budget skip must not stage a run"
        );

        // Raising the budget retries the same completed sessions: the skipped
        // pass must not advance the scheduler's cadence anchor.
        let outcome =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();
        assert_eq!(outcome.experience_runs, 1, "{outcome:?}");
        assert_eq!(outcome.reviewed, 0, "{outcome:?}");
        assert_eq!(outcome.errors, 0, "{outcome:?}");

        // The proposal is staged pending (require_approval), through the
        // same table the per-session path uses.
        let pending = store
            .reader
            .list_auto_improve_proposals(
                ws,
                project,
                Some(ai_memory_store::AutoImproveProposalStatus::Pending),
                10,
            )
            .await
            .unwrap();
        assert_eq!(pending.len(), 1, "{pending:?}");
        assert_eq!(
            pending[0].target_path.as_str(),
            "procedures/cross-session-release.md"
        );

        // Cadence anchored: an immediate second tick runs nothing.
        let outcome2 =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();
        assert_eq!(outcome2.experience_runs, 0, "{outcome2:?}");

        // Post-audit regression: approving the proposal must land an
        // OKF-conformant FILE (type + generated), like every other write
        // path — the approve emit used to skip disk conformance, which
        // blocked export-okf and phantom-superseded on the next reindex
        // after a binary upgrade.
        wiki.approve_auto_improve_proposal(
            ws,
            project,
            pending[0].id,
            ActorContext::anonymous(),
            None,
            None,
        )
        .await
        .unwrap();
        let approved = std::fs::read_to_string(
            tmp.path()
                .join("wiki")
                .join(ws.to_string())
                .join(project.to_string())
                .join("procedures/cross-session-release.md"),
        )
        .unwrap();
        assert!(approved.contains("type: Procedure"), "{approved}");
        assert!(approved.contains("generated:"), "{approved}");
    }

    /// Below the cadence floor nothing runs at all — no LLM call, no
    /// staging (the PanicLlm proves the LLM is never touched).
    #[tokio::test]
    async fn experience_pass_stays_quiet_below_the_cadence_floor() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(ws, "scratch", None)
            .await
            .unwrap();
        initialize_auto_improve_scheduler_scopes(&store.reader, &store.writer)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(ai_memory_core::NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id: ws,
                project_id: project,
                agent_kind: ai_memory_core::AgentKind::OpenCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store.writer.end_session(session_id, None).await.unwrap();

        let settings = ScheduledAutoImproveSettings {
            review: AutoImproveReviewConfig::default(),
            require_approval: true,
            require_approval_prefixes: Vec::new(),
            min_session_age_secs: 0,
            max_sessions_per_tick: 10,
            experience: Some(crate::ExperienceConfig {
                sessions: 10,
                min_new_sessions: 3,
                ..crate::ExperienceConfig::default()
            }),
        };
        let llms = LlmProviders {
            default: Some(Arc::new(PanicLlm)),
            ..Default::default()
        };
        let outcome =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();
        assert_eq!(outcome.experience_runs, 0, "{outcome:?}");
    }

    /// Proposes exactly one page, so a pre-existing pending proposal for that
    /// same page is guaranteed to collide.
    struct OneProposalLlm;

    impl LlmProvider for OneProposalLlm {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn model(&self) -> &str {
            "fake-model"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Ok(ChatResponse {
                    text: "unused".into(),
                    usage: None,
                    model: "fake-model".into(),
                })
            })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Ok(serde_json::json!({
                    "summary": "found one durable procedure",
                    "proposals": [{
                        "operation": "create_or_update",
                        "path": COLLIDING_PATH,
                        "title": "Release Procedure",
                        "kind": "procedure",
                        "confidence": 0.91,
                        "rationale": "The session repeated a release workflow with verification.",
                        "evidence": [{"page": "sessions/test.md", "quote": "run the full gate before release"}],
                        "body_markdown": "# Release Procedure\n\nRun the full gate before release."
                    }],
                    "rejected_candidates": []
                }))
            })
        }
    }

    /// Proposes one `_rules/` page and one `gotchas/` page in the same run,
    /// so the approval-prefix decision is exercised on both sides of the
    /// match in a single execution.
    struct PrefixProposalsLlm;

    impl LlmProvider for PrefixProposalsLlm {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn model(&self) -> &str {
            "fake-model"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Ok(ChatResponse {
                    text: "unused".into(),
                    usage: None,
                    model: "fake-model".into(),
                })
            })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Ok(serde_json::json!({
                    "summary": "one rule and one gotcha",
                    "proposals": [
                        {
                            "operation": "create_or_update",
                            "path": "_rules/existing.md",
                            "title": "Existing rule",
                            "kind": "rule",
                            "confidence": 0.93,
                            "rationale": "The scope should be extended.",
                            "evidence": [{"page": "session", "quote": "durable lesson"}],
                            "edit_mode": "patch",
                            "edits": [
                                {"op": "append", "anchor": "## Scope", "content": "Added by the review."}
                            ]
                        },
                        {
                            "operation": "create_or_update",
                            "path": "_rules/x.md",
                            "title": "Durable Rule",
                            "kind": "rule",
                            "confidence": 0.92,
                            "rationale": "The session established an explicit rule.",
                            "evidence": [{"page": "sessions/test.md", "quote": "always run the gate"}],
                            "body_markdown": "# Durable Rule\n\nAlways run the gate before release."
                        },
                        {
                            "operation": "create_or_update",
                            "path": "gotchas/y.md",
                            "title": "Release Gotcha",
                            "kind": "gotcha",
                            "confidence": 0.9,
                            "rationale": "A reproducible pitfall surfaced in the session.",
                            "evidence": [{"page": "sessions/test.md", "quote": "the deploy failed"}],
                            "body_markdown": "# Release Gotcha\n\nDeploy fails without the gate."
                        }
                    ],
                    "rejected_candidates": []
                }))
            })
        }
    }

    const COLLIDING_PATH: &str = "procedures/release.md";

    /// Open a stale session in `proj` and let the abandoned-session sweep
    /// close it: the session ends with no page and the sweep's claim parked
    /// (exhausted attempts, the sweep's marker error). Returns the session.
    async fn seed_swept_session(
        store: &Store,
        ws: WorkspaceId,
        proj: ProjectId,
        now: i64,
    ) -> SessionId {
        let one_hour_us = 3_600 * 1_000_000;
        let swept = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: Some(now - 49 * one_hour_us),
                id: swept,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::Other,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        for i in 0..3 {
            store
                .writer
                .insert_observation(Sanitized::new(
                    NewObservation {
                        occurred_at: Some(now - 49 * one_hour_us + i as i64),
                        session_id: swept,
                        workspace_id: ws,
                        project_id: proj,
                        kind: if i == 0 {
                            ObservationKind::SessionStart
                        } else {
                            ObservationKind::UserPrompt
                        },
                        extension: None,
                        source_event: None,
                        title: format!("event {i}"),
                        body: "run the full gate before release".into(),
                        importance: 5,
                        file_path: None,
                        trust_class: None,
                    },
                    &Sanitizer::builtin(),
                ))
                .await
                .unwrap();
        }
        let closed = store
            .writer
            .close_abandoned_sessions(now - 48 * one_hour_us)
            .await
            .unwrap();
        assert_eq!(closed, 1, "the stale session must be closed by the sweep");
        swept
    }

    async fn seed_reviewable_session(store: &Store, ws: WorkspaceId, proj: ProjectId) -> SessionId {
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::Other,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        for i in 0..3 {
            store
                .writer
                .insert_observation(Sanitized::new(
                    NewObservation {
                        occurred_at: None,
                        session_id,
                        workspace_id: ws,
                        project_id: proj,
                        kind: if i == 0 {
                            ObservationKind::SessionStart
                        } else {
                            ObservationKind::UserPrompt
                        },
                        extension: None,
                        source_event: None,
                        title: format!("event {i}"),
                        body: "run the full gate before release".into(),
                        importance: 5,
                        file_path: None,
                        trust_class: None,
                    },
                    &Sanitizer::builtin(),
                ))
                .await
                .unwrap();
        }
        store.writer.end_session(session_id, None).await.unwrap();
        session_id
    }

    /// Stage a pending proposal for `COLLIDING_PATH` in the same unattributed
    /// bucket the scheduler stages into, so the scheduler's own proposal hits
    /// the one-pending-per-target rule.
    async fn stage_blocking_proposal(store: &Store, ws: WorkspaceId, proj: ProjectId) {
        let staged = store
            .writer
            .stage_auto_improve_run(StageAutoImproveRun {
                sanitizer: Sanitizer::builtin(),
                workspace_id: ws,
                project_id: proj,
                session_id: None,
                provider: None,
                model: None,
                summary: Some("pre-existing pending proposal".into()),
                warnings_json: serde_json::json!([]),
                rejected_candidates_json: serde_json::json!([]),
                config_json: serde_json::json!({}),
                proposal_actor: ActorContext::default(),
                proposals: vec![NewAutoImproveProposal {
                    operation: AutoImproveProposalOperation::Create,
                    target_path: PagePath::new(COLLIDING_PATH.to_string()).unwrap(),
                    kind: "procedure".into(),
                    title: "Release Procedure".into(),
                    confidence: 0.9,
                    rationale: "already awaiting review".into(),
                    evidence_json: serde_json::json!([]),
                    body_markdown: "# Release Procedure\n".into(),
                    artifact_sha256: None,
                    edit_mode: None,
                    patch_json: None,
                    expected_base_body_sha256: None,
                }],
            })
            .await
            .unwrap();
        assert_eq!(staged.proposal_ids.len(), 1, "fixture must actually stage");
    }

    /// The unattended path has no response for anyone to read, so a proposal the
    /// store declines must surface in the typed tick outcome (which the warning
    /// log mirrors). Without it, a run that lost its only proposal to a
    /// collision is byte-identical to a run that produced nothing. The
    /// assertion reads `skipped_proposals` — pushed from the same `run.skipped`
    /// the warning loop logs — rather than a capturing subscriber: a callsite's
    /// cached `Interest` is computed process-wide by whichever thread first
    /// executes it, and under a single-process harness a sibling test can
    /// register the `warn!` callsite with no subscriber installed, silencing it
    /// for this test.
    #[tokio::test]
    async fn a_scheduled_run_reports_a_collision_in_its_outcome() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "proj", None)
            .await
            .unwrap();
        let session_id = seed_reviewable_session(&store, ws, proj).await;
        stage_blocking_proposal(&store, ws, proj).await;

        let settings = ScheduledAutoImproveSettings {
            review: AutoImproveReviewConfig {
                // The fixture session is short and small; the preflight gates
                // are not what this test is about.
                min_observations: 3,
                min_session_duration_secs: 0,
                ..AutoImproveReviewConfig::default()
            },
            require_approval: true,
            require_approval_prefixes: Vec::new(),
            min_session_age_secs: 0,
            max_sessions_per_tick: 10,
            experience: None,
        };
        let llm: Arc<dyn LlmProvider> = Arc::new(OneProposalLlm);
        let llms = LlmProviders {
            default: Some(Arc::clone(&llm)),
            ..Default::default()
        };
        let ctx = ScheduledAutoImproveContext {
            reader: &store.reader,
            writer: &store.writer,
            wiki: &wiki,
            llm: &llm,
            workspace_id: ws,
            project_id: proj,
            settings: &settings,
        };

        let run = run_scheduled_auto_improve(&ctx, session_id).await.unwrap();
        assert_eq!(run.proposals, 0, "the only proposal collided");
        assert_eq!(
            run.skipped.len(),
            1,
            "the outcome must carry the drop, not just the surviving count"
        );
        assert_eq!(run.skipped[0].target_path, COLLIDING_PATH);

        let tick_session = seed_reviewable_session(&store, ws, proj).await;
        let tick =
            run_auto_improve_scheduler_tick(&store.reader, &store.writer, &wiki, &llms, &settings)
                .await
                .unwrap();
        assert_eq!(tick.errors, 0);
        assert!(
            tick.reviewed >= 1,
            "the new session must have been reviewed"
        );
        assert_eq!(tick.skipped, 1, "the tick must count the dropped proposal");
        assert_ne!(tick_session, session_id);

        assert_eq!(
            tick.skipped_proposals.len(),
            1,
            "the tick must carry the dropped proposal, not just the count"
        );
        assert_eq!(tick.skipped_proposals[0].target_path, COLLIDING_PATH);
    }

    /// One execution, two proposals under `_rules/` and one `gotchas/`:
    /// require_approval is off, so only the prefix-matching ones stay pending
    /// and their pages are never written. The prefixes are recorded in the
    /// run metadata next to `require_approval`.
    #[tokio::test]
    async fn auto_improve_scheduler_holds_prefix_matching_proposal_and_applies_the_rest() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone())
            .unwrap()
            .with_store_reader(store.reader.clone());
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "proj", None)
            .await
            .unwrap();
        wiki.write_page(ai_memory_wiki::WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new("_rules/existing.md").unwrap(),
            frontmatter: serde_json::json!({"kind": "rule"}),
            body: "# Existing rule\n\nBase text.\n\n## Scope\n\nApplies here.\n".into(),
            tier: ai_memory_core::Tier::Working,
            pinned: false,
            title: Some("Existing rule".into()),
            admission_ctx: None,
            author_id: None,
            actor: ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
        let base_body = store
            .reader
            .page_body_by_ids(ws, proj, "_rules/existing.md")
            .await
            .unwrap()
            .unwrap();
        let session_id = seed_reviewable_session(&store, ws, proj).await;

        let settings = ScheduledAutoImproveSettings {
            review: AutoImproveReviewConfig {
                min_observations: 3,
                min_session_duration_secs: 0,
                ..AutoImproveReviewConfig::default()
            },
            require_approval: false,
            require_approval_prefixes: vec!["_rules/".to_string()],
            min_session_age_secs: 0,
            max_sessions_per_tick: 10,
            experience: None,
        };
        let llm: Arc<dyn LlmProvider> = Arc::new(PrefixProposalsLlm);
        let ctx = ScheduledAutoImproveContext {
            reader: &store.reader,
            writer: &store.writer,
            wiki: &wiki,
            llm: &llm,
            workspace_id: ws,
            project_id: proj,
            settings: &settings,
        };

        let run = run_scheduled_auto_improve(&ctx, session_id).await.unwrap();
        assert_eq!(run.proposals, 3, "every proposal must stage");
        assert_eq!(run.approved, 1, "only the non-matching proposal is applied");
        assert_eq!(run.pending, 2, "both prefix-matching proposals are held");

        let proposals = store
            .reader
            .list_auto_improve_proposals(ws, proj, None, 10)
            .await
            .unwrap();
        let by_path: std::collections::HashMap<&str, ai_memory_store::AutoImproveProposalStatus> =
            proposals
                .iter()
                .map(|p| (p.target_path.as_str(), p.status))
                .collect();
        assert_eq!(
            by_path.get("_rules/x.md"),
            Some(&ai_memory_store::AutoImproveProposalStatus::Pending),
            "the prefix-matching proposal must stay pending"
        );
        assert_eq!(
            by_path.get("_rules/existing.md"),
            Some(&ai_memory_store::AutoImproveProposalStatus::Pending),
            "a patch to a prefix-matching page stays pending too"
        );
        assert_eq!(
            by_path.get("gotchas/y.md"),
            Some(&ai_memory_store::AutoImproveProposalStatus::Approved)
        );
        assert_eq!(
            store
                .reader
                .page_body_by_ids(ws, proj, "_rules/existing.md")
                .await
                .unwrap()
                .map(|page| page.body),
            Some(base_body.body),
            "a held patch must not write its target page"
        );
        assert!(
            store
                .reader
                .page_body_by_ids(ws, proj, "_rules/x.md")
                .await
                .unwrap()
                .is_none(),
            "a held proposal must not write its target page"
        );
        assert!(
            store
                .reader
                .page_body_by_ids(ws, proj, "gotchas/y.md")
                .await
                .unwrap()
                .is_some(),
            "the sibling proposal must be applied"
        );

        let db = rusqlite::Connection::open(store.db_path()).unwrap();
        let config_json: String = db
            .query_row(
                "SELECT config_json FROM auto_improve_runs WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3",
                rusqlite::params![run.run_id.as_bytes(), ws.as_bytes(), proj.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(&config_json).unwrap();
        assert_eq!(json["require_approval"], false);
        assert_eq!(
            json["require_approval_prefixes"],
            serde_json::json!(["_rules/"])
        );
    }

    /// Fail closed at the scheduler decision point: a missing row or an
    /// unreadable table holds the proposal pending, never approves it.
    #[tokio::test]
    async fn auto_improve_scheduler_holds_a_proposal_whose_detail_is_unreadable() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "proj", None)
            .await
            .unwrap();
        let prefixes = vec!["_rules/".to_string()];

        let missing = AutoImproveProposalId::new();
        assert!(
            held_by_require_approval_prefixes(&store.reader, ws, proj, missing, &prefixes).await,
            "an unreadable detail must hold the proposal"
        );

        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute_batch(
            "ALTER TABLE auto_improve_proposals RENAME TO auto_improve_proposals_broken",
        )
        .unwrap();
        let broken =
            held_by_require_approval_prefixes(&store.reader, ws, proj, missing, &prefixes).await;
        conn.execute_batch(
            "ALTER TABLE auto_improve_proposals_broken RENAME TO auto_improve_proposals",
        )
        .unwrap();
        assert!(
            broken,
            "a read error must hold the proposal, not approve it"
        );
    }
}
