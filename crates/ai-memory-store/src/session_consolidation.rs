//! Durable queue state for SessionEnd and open-session checkpoint LLM work.

use ai_memory_core::{NewObservation, ObservationId, ProjectId, SessionId, WorkspaceId};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use crate::error::{StoreError, StoreResult};

/// Maximum provider attempts for one immutable observation generation under
/// standard (non-outage) failures.
pub const SESSION_CONSOLIDATION_MAX_ATTEMPTS: u32 = 5;

/// Hard attempt cap for transport-unreachable consolidation failures (5 fast
/// attempts plus 7 slow outage retries).
pub const TRANSPORT_RECOVERY_MAX_ATTEMPTS: u32 = 12;

/// Redacted queue error string recorded when the LLM provider could not be
/// reached at the HTTP transport layer (`LlmError::Http` with no HTTP status).
pub const TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR: &str =
    "consolidation failed: class=http status=none";

const FALLBACK_TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR: &str =
    "consolidation failed: class=fallback-transport-unreachable status=none";

/// One atomically claimed session-consolidation job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionConsolidationJob {
    session_id: SessionId,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    generation: u64,
    attempts: u32,
    pub(crate) claim_id: Uuid,
    attempt_spent: bool,
    /// Request covered by the worker's observation read, not its earlier claim.
    pub(crate) snapshot_request: Option<i64>,
}

impl SessionConsolidationJob {
    /// Session whose observations must be consolidated.
    #[must_use]
    pub const fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Owning workspace.
    #[must_use]
    pub const fn workspace_id(&self) -> WorkspaceId {
        self.workspace_id
    }

    /// Owning project.
    #[must_use]
    pub const fn project_id(&self) -> ProjectId {
        self.project_id
    }

    /// Observation count covered by this immutable job.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// One-based provider attempt number.
    #[must_use]
    pub const fn attempts(&self) -> u32 {
        self.attempts
    }
}

/// Whether the session must already have ended, or may be in any state.
enum EnqueueEligibility {
    EndedSession,
    AnySession,
}

/// Read the latest rule-based page that the session end actually recorded.
/// A newer edit breaks the page-id join even if it kept the original footer.
/// A resumed session keeps its end time, so also check the capture watermark.
pub(crate) fn heuristic_candidates(
    conn: &Connection,
    ws: WorkspaceId,
    project: ProjectId,
    min_observations: u32,
    limit: u32,
    only: &[SessionId],
) -> StoreResult<Vec<SessionId>> {
    // On the writer, seek the confirmed primary keys instead of walking the
    // entire project while holding the write lock.
    let selection = if only.is_empty() {
        ""
    } else {
        "AND s.id IN (SELECT unhex(replace(value, '-', '')) FROM json_each(?5))"
    };
    let sql = format!(
        "SELECT s.id FROM sessions s
         JOIN pages p ON p.id = s.summary_page_id AND p.is_latest = 1
           AND p.workspace_id = s.workspace_id AND p.project_id = s.project_id
         WHERE s.workspace_id = ?1 AND s.project_id = ?2 AND s.ended_at IS NOT NULL
           AND s.ended_observation_count >= ?3
           AND (p.expires_at IS NULL OR p.expires_at > ?4)
           AND p.tier = 'episodic' AND p.pinned = 0
           AND json_extract(p.frontmatter_json, '$.consolidated_by') IS NULL
           AND p.path = 'sessions/' || json_extract(p.frontmatter_json, '$.session_id') || '.md'
           AND replace(json_extract(p.frontmatter_json, '$.session_id'), '-', '') = lower(hex(s.id))
           AND coalesce(json_extract(p.frontmatter_json, '$.consolidated'), 0) = 0
           AND rtrim(p.body, char(10) || char(13) || ' ') GLOB '*_Synthesised by ai-memory (M3, no-LLM heuristic)._'
           {selection}
           AND NOT EXISTS (SELECT 1 FROM session_consolidation_jobs WHERE session_id = s.id)
           AND NOT EXISTS (SELECT 1 FROM purged_sessions WHERE session_id = s.id)
           AND NOT EXISTS (SELECT 1 FROM observations WHERE session_id = s.id
                           AND (workspace_id != s.workspace_id OR project_id != s.project_id))
           AND (SELECT count(*) FROM observations WHERE session_id = s.id) = s.ended_observation_count
           AND EXISTS (SELECT 1 FROM observations WHERE session_id = s.id AND {substantive})
         ORDER BY s.ended_at, s.id LIMIT ?6",
        substantive = crate::reader::SUBSTANTIVE_OBSERVATION_KIND_SQL,
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![
        ws.as_bytes(),
        project.as_bytes(),
        min_observations,
        Timestamp::now().as_microsecond(),
        serde_json::to_string(only)?,
        limit
    ])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        ids.push(parse_session_id(&row.get::<_, Vec<u8>>(0)?)?);
    }
    Ok(ids)
}

pub(crate) fn enqueue_heuristic(
    conn: &mut Connection,
    ws: WorkspaceId,
    project: ProjectId,
    min_observations: u32,
    only: &[SessionId],
) -> StoreResult<Vec<SessionId>> {
    if only.is_empty() || only.len() > 100 {
        return Ok(Vec::new());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut queued = Vec::new();
    for id in heuristic_candidates(&tx, ws, project, min_observations, 100, only)? {
        if enqueue_in_tx(&tx, ws, project, id)? {
            queued.push(id);
        }
    }
    tx.commit()?;
    Ok(queued)
}

/// Enqueue the current observation generation for an ended session.
///
/// Returns `true` only when a new generation was inserted. A duplicate end,
/// missing session, mismatched scope, open session, or observation-less session
/// returns `false` without creating work.
pub fn enqueue(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    session_id: SessionId,
) -> StoreResult<bool> {
    enqueue_eligible(
        conn,
        workspace_id,
        project_id,
        session_id,
        EnqueueEligibility::EndedSession,
    )
}

/// Enqueue the current observation generation for a session checkpoint
/// (PreCompact / PostCompaction).
///
/// Returns `true` only when a new generation was inserted. A duplicate of the
/// same generation, a missing or mismatched scope, or an observation-less
/// session returns `false` without creating work. The session may already have
/// ended: a resumed session keeps its `ended_at` while it captures again, and a
/// checkpoint there has just replaced the page with the rule-based one, so the
/// rewrite must still be queued. Generations order it against SessionEnd's
/// job: the later one covers more observations and supersedes a pending
/// older one.
pub fn enqueue_checkpoint(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    session_id: SessionId,
) -> StoreResult<bool> {
    enqueue_eligible(
        conn,
        workspace_id,
        project_id,
        session_id,
        EnqueueEligibility::AnySession,
    )
}

fn enqueue_eligible(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    session_id: SessionId,
    eligibility: EnqueueEligibility,
) -> StoreResult<bool> {
    let tx = conn.transaction()?;
    let inserted = enqueue_eligible_in_tx(&tx, workspace_id, project_id, session_id, eligibility)?;
    tx.commit()?;
    Ok(inserted)
}

/// [`enqueue`] inside a caller-owned transaction: the job insert commits or
/// rolls back WITH the caller's effect, so a failed enqueue can never leave
/// an ended session behind without its consolidation job.
///
/// Returns `true` only when a new generation was inserted. A duplicate
/// generation, missing session, mismatched scope, open session, or
/// observation-less session returns `false` without creating work.
///
/// # Errors
/// Propagates SQL errors; the caller rolls back its own transaction.
pub fn enqueue_in_tx(
    tx: &Transaction<'_>,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    session_id: SessionId,
) -> StoreResult<bool> {
    enqueue_eligible_in_tx(
        tx,
        workspace_id,
        project_id,
        session_id,
        EnqueueEligibility::EndedSession,
    )
}

fn enqueue_eligible_in_tx(
    tx: &Transaction<'_>,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    session_id: SessionId,
    eligibility: EnqueueEligibility,
) -> StoreResult<bool> {
    let now = Timestamp::now().as_microsecond();
    let (inserted, supersede_bound_sql) = match eligibility {
        EnqueueEligibility::EndedSession => {
            // Use the persisted end watermark (`ended_observation_count`) as
            // the job generation rather than live `COUNT(o.id)` (#2504). An
            // empty resume appends `SessionStart` without re-ending the
            // session; using live count would cause `AlreadyEnded` crash
            // recovery to enqueue a duplicate consolidation job and supersede
            // a still-pending job for the real end.
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO session_consolidation_jobs \
                 (session_id, workspace_id, project_id, generation, state, requested_at, \
                  next_attempt_at, started_at, completed_at, attempts, claim_id, last_error) \
                 SELECT s.id, s.workspace_id, s.project_id, s.ended_observation_count, \
                        'pending', ?4, ?4, NULL, NULL, 0, NULL, NULL \
                 FROM sessions s \
                 WHERE s.id = ?1 AND s.workspace_id = ?2 AND s.project_id = ?3 \
                   AND s.ended_at IS NOT NULL \
                   AND s.ended_observation_count > 0",
                params![
                    session_id.as_bytes(),
                    workspace_id.as_bytes(),
                    project_id.as_bytes(),
                    now,
                ],
            )?;
            (
                inserted,
                "(SELECT ended_observation_count FROM sessions WHERE id = ?2)",
            )
        }
        EnqueueEligibility::AnySession => {
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO session_consolidation_jobs \
                 (session_id, workspace_id, project_id, generation, state, requested_at, \
                  next_attempt_at, started_at, completed_at, attempts, claim_id, last_error) \
                 SELECT s.id, s.workspace_id, s.project_id, COUNT(o.id), 'pending', ?4, \
                        ?4, NULL, NULL, 0, NULL, NULL \
                 FROM sessions s \
                 JOIN observations o ON o.session_id = s.id \
                 WHERE s.id = ?1 AND s.workspace_id = ?2 AND s.project_id = ?3 \
                 GROUP BY s.id, s.workspace_id, s.project_id \
                 HAVING COUNT(o.id) > 0",
                params![
                    session_id.as_bytes(),
                    workspace_id.as_bytes(),
                    project_id.as_bytes(),
                    now,
                ],
            )?;
            (
                inserted,
                "(SELECT COUNT(*) FROM observations WHERE session_id = ?2)",
            )
        }
    };
    // A newer pending generation subsumes an older one because consolidation
    // reads the session's current observations. Running work keeps its lease:
    // it may already have read the older snapshot, so the new generation must
    // still run afterward.
    let supersede_sql = format!(
        "UPDATE session_consolidation_jobs \
         SET state = 'superseded', completed_at = ?1, claim_id = NULL, \
             last_error = 'superseded by a newer observation generation' \
         WHERE session_id = ?2 AND state = 'pending' \
           AND generation < {supersede_bound_sql}"
    );
    tx.execute(&supersede_sql, params![now, session_id.as_bytes()])?;
    Ok(inserted == 1)
}

/// A late answer changes the input to an existing end job, not the end
/// itself. Pending work (including backoff) will read it anyway. A running
/// lease must settle on its own, and a failure stays terminal.
pub(crate) fn refresh_late_reply(
    tx: &Transaction<'_>,
    obs: &NewObservation,
    id: ObservationId,
    ended_count: u64,
    now: i64,
) -> StoreResult<()> {
    if crate::reader::session_has_substantive_work_after_watermark(tx, obs.session_id, ended_count)?
    {
        return Ok(());
    }
    // A retry can carry a fresh ingest key. Compare only stored, sanitized
    // replies from this turn, in insertion order even for backdated events.
    // Advance strictly even when two deliveries share a clock tick.
    let changed = tx.execute(
        &format!(
            "UPDATE session_consolidation_jobs AS job \
             SET requested_at = MAX(?4, requested_at + 1) \
             WHERE session_id = ?1 AND workspace_id = ?2 AND project_id = ?3 \
               AND generation = ?5 AND state IN ('running', 'completed') \
               AND NOT EXISTS (SELECT 1 FROM session_consolidation_jobs newer \
                   WHERE newer.session_id = ?1 AND newer.generation > job.generation) \
               AND NOT EXISTS (SELECT 1 FROM observations INDEXED BY idx_observations_session \
                   WHERE session_id = ?1 AND workspace_id = ?2 AND project_id = ?3 \
                     AND kind = 'stop' AND id <> ?6 AND body = ?7 \
                     AND rowid > COALESCE((SELECT MAX(rowid) FROM observations \
                         WHERE session_id = ?1 AND {}), 0))",
            crate::reader::SUBSTANTIVE_OBSERVATION_KIND_SQL
        ),
        params![
            obs.session_id.as_bytes(),
            obs.workspace_id.as_bytes(),
            obs.project_id.as_bytes(),
            now,
            ended_count,
            id.as_bytes(),
            obs.body
        ],
    )?;
    if changed == 1 {
        reopen_completed(tx, obs.session_id, ended_count, now)?;
    }
    Ok(())
}

/// Only a successful pass can hand a missed request a fresh retry budget.
/// A newer end or checkpoint owns its own queue entry and covers the reply.
fn reopen_completed(
    tx: &Transaction<'_>,
    session_id: SessionId,
    generation: u64,
    now: i64,
) -> StoreResult<()> {
    tx.execute(
        &format!(
            "UPDATE session_consolidation_jobs AS job \
             SET state = 'pending', next_attempt_at = ?3, started_at = NULL, \
                 completed_at = NULL, attempts = 0 \
             WHERE session_id = ?1 AND generation = ?2 AND state = 'completed' \
               AND EXISTS (SELECT 1 FROM sessions \
                   WHERE id = ?1 AND ended_at IS NOT NULL AND ended_observation_count = ?2 \
                     AND workspace_id = job.workspace_id AND project_id = job.project_id) \
               AND NOT EXISTS (SELECT 1 FROM session_consolidation_jobs newer \
                   WHERE newer.session_id = ?1 AND newer.generation > ?2) \
               AND (job.workspace_id, job.project_id) = ({}) \
               AND NOT EXISTS (SELECT 1 FROM pages \
                   WHERE workspace_id = job.workspace_id AND project_id = job.project_id \
                     AND path = ?4 AND is_latest = 1 \
                     AND json_extract(frontmatter_json, '$.consolidated_by') = 'agent')",
            crate::reader::SESSION_SCOPE_FROM_OBSERVATIONS_SQL,
        ),
        params![
            session_id.as_bytes(),
            generation,
            now,
            format!("sessions/{session_id}.md")
        ],
    )?;
    Ok(())
}

/// Claim the next due job in fair per-`(workspace_id, project_id)` round-robin
/// order, including a running job whose lease expired.
pub fn claim_next(
    conn: &mut Connection,
    now: i64,
    stale_before: i64,
) -> StoreResult<Option<SessionConsolidationJob>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Failure at the cap is terminal and records an error. A pending job at
    // the cap without an error is a released final attempt and can resume.
    // Ordering alternates across projects by each project's latest `started_at`
    // (0 when never started), breaking same-microsecond ties by per-project
    // started count, then intra-project FIFO (`requested_at ASC, generation ASC`).
    // A deferred job, the only pending one with a `started_at`, counts as
    // requested when it is due again, so it goes behind the work it held up.
    // Materialize the ordering keys for each eligible project so the writer
    // scans that project's history once even when it has many due jobs.
    let row = tx
        .query_row(
            "WITH due_jobs AS MATERIALIZED ( \
                 SELECT session_id, workspace_id, project_id, generation, attempts, state, \
                        CASE WHEN state = 'pending' AND started_at IS NOT NULL \
                             THEN next_attempt_at ELSE requested_at END AS requested_at \
                 FROM session_consolidation_jobs \
                 WHERE (state = 'pending' AND next_attempt_at <= ?2 \
                        AND (attempts < ?1 OR (attempts = ?1 AND last_error IS NULL))) \
                    OR (state = 'running' AND attempts <= ?1 AND started_at <= ?3) \
             ), project_history AS MATERIALIZED ( \
                 SELECT job.workspace_id, job.project_id, \
                        COALESCE(( \
                            SELECT MAX(prior.started_at) \
                            FROM session_consolidation_jobs AS prior \
                            WHERE prior.workspace_id = job.workspace_id \
                              AND prior.project_id = job.project_id \
                              AND prior.started_at IS NOT NULL \
                        ), 0) AS last_started, \
                        ( \
                            SELECT COUNT(*) \
                            FROM session_consolidation_jobs AS prior \
                            WHERE prior.workspace_id = job.workspace_id \
                              AND prior.project_id = job.project_id \
                              AND prior.started_at IS NOT NULL \
                        ) AS started_count \
                 FROM due_jobs AS job \
                 GROUP BY job.workspace_id, job.project_id \
             ) \
             SELECT job.session_id, job.workspace_id, job.project_id, job.generation, job.attempts, job.state \
             FROM due_jobs AS job \
             JOIN project_history AS history USING (workspace_id, project_id) \
             ORDER BY history.last_started ASC, history.started_count ASC, job.requested_at ASC, job.generation ASC \
             LIMIT 1",
            params![
                i64::from(TRANSPORT_RECOVERY_MAX_ATTEMPTS),
                now,
                stale_before
            ],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((session, workspace, project, generation, attempts, state)) = row else {
        tx.commit()?;
        return Ok(None);
    };

    let session_id = parse_session_id(&session)?;
    let workspace_id = parse_workspace_id(&workspace)?;
    let project_id = parse_project_id(&project)?;
    let generation = u64::try_from(generation).map_err(|_| {
        StoreError::MalformedRecord("negative session consolidation generation".into())
    })?;
    let attempts = u32::try_from(attempts).map_err(|_| {
        StoreError::MalformedRecord("invalid session consolidation attempt count".into())
    })?;
    let attempt_spent = match state.as_str() {
        "pending" => attempts < TRANSPORT_RECOVERY_MAX_ATTEMPTS,
        "running" => false,
        other => {
            return Err(StoreError::MalformedRecord(format!(
                "invalid claimable session consolidation state: {other}"
            )));
        }
    };
    let claimed_attempts = attempts.saturating_add(u32::from(attempt_spent));
    let claim_id = Uuid::new_v4();
    let changed = tx.execute(
        "UPDATE session_consolidation_jobs \
         SET state = 'running', started_at = ?1, completed_at = NULL, \
             attempts = ?7, \
             claim_id = ?2, last_error = NULL \
         WHERE session_id = ?3 AND generation = ?4 \
           AND attempts = ?5 \
           AND ((state = 'pending' AND next_attempt_at <= ?1) \
             OR (state = 'running' AND started_at <= ?6))",
        params![
            now,
            claim_id.as_bytes(),
            session_id.as_bytes(),
            i64::try_from(generation).unwrap_or(i64::MAX),
            i64::from(attempts),
            stale_before,
            i64::from(claimed_attempts),
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::InvalidState(
            "session consolidation job changed while being claimed".into(),
        ));
    }
    tx.commit()?;
    Ok(Some(SessionConsolidationJob {
        session_id,
        workspace_id,
        project_id,
        generation,
        attempts: claimed_attempts,
        claim_id,
        attempt_spent,
        snapshot_request: None,
    }))
}

/// Mark a claimed job complete. A stale claim cannot complete a newer lease.
pub fn complete(conn: &mut Connection, job: &SessionConsolidationJob) -> StoreResult<()> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let requested = tx
        .query_row(
            "UPDATE session_consolidation_jobs \
             SET state = 'completed', completed_at = ?1, claim_id = NULL, last_error = NULL \
             WHERE session_id = ?2 AND generation = ?3 \
               AND state = 'running' AND claim_id = ?4 RETURNING requested_at",
            params![
                now,
                job.session_id.as_bytes(),
                generation_i64(job),
                job.claim_id.as_bytes(),
            ],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .ok_or_else(stale_claim)?;
    // A new turn can also start between the late reply and this commit.
    // Let its checkpoint or end cover both rather than running mid-turn.
    if job.snapshot_request.is_some_and(|seen| requested > seen)
        && !crate::reader::session_has_substantive_work_after_watermark(
            &tx,
            job.session_id,
            job.generation,
        )?
    {
        reopen_completed(&tx, job.session_id, job.generation, now)?;
    }
    tx.commit()?;
    Ok(())
}

/// Record a provider failure and either schedule another attempt or terminate.
pub fn fail(
    conn: &mut Connection,
    job: &SessionConsolidationJob,
    error: &str,
    retry_at: Option<i64>,
) -> StoreResult<()> {
    let now = Timestamp::now().as_microsecond();
    let error = truncate_error(error);
    let max_attempts = if matches!(
        error.as_str(),
        TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR
            | FALLBACK_TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR
    ) {
        TRANSPORT_RECOVERY_MAX_ATTEMPTS
    } else {
        SESSION_CONSOLIDATION_MAX_ATTEMPTS
    };
    if job.attempts >= max_attempts || retry_at.is_none() {
        let changed = conn.execute(
            "UPDATE session_consolidation_jobs \
             SET state = 'failed', completed_at = ?1, claim_id = NULL, last_error = ?2 \
             WHERE session_id = ?3 AND generation = ?4 \
               AND state = 'running' AND claim_id = ?5",
            params![
                now,
                error,
                job.session_id.as_bytes(),
                generation_i64(job),
                job.claim_id.as_bytes(),
            ],
        )?;
        require_claim_update(changed)
    } else {
        let retry_at = retry_at.unwrap_or(now);
        let changed = conn.execute(
            "UPDATE session_consolidation_jobs \
             SET state = 'pending', next_attempt_at = ?1, started_at = NULL, \
                 claim_id = NULL, last_error = ?2 \
             WHERE session_id = ?3 AND generation = ?4 \
               AND state = 'running' AND claim_id = ?5",
            params![
                retry_at,
                error,
                job.session_id.as_bytes(),
                generation_i64(job),
                job.claim_id.as_bytes(),
            ],
        )?;
        require_claim_update(changed)
    }
}

/// Release an in-flight claim without spending an attempt: at once during
/// graceful shutdown, or no earlier than `defer_until`. A deferred job keeps
/// its `started_at`, which sends it and its project to the back of the queue.
pub fn release(
    conn: &mut Connection,
    job: &SessionConsolidationJob,
    defer_until: Option<i64>,
) -> StoreResult<()> {
    let now = Timestamp::now().as_microsecond();
    let changed = conn.execute(
        "UPDATE session_consolidation_jobs \
         SET state = 'pending', next_attempt_at = ?1, \
             started_at = CASE WHEN ?6 THEN started_at END, \
             attempts = CASE WHEN ?2 = 1 AND attempts > 0 THEN attempts - 1 ELSE attempts END, \
             claim_id = NULL \
         WHERE session_id = ?3 AND generation = ?4 \
           AND state = 'running' AND claim_id = ?5",
        params![
            defer_until.unwrap_or(now),
            i64::from(job.attempt_spent),
            job.session_id.as_bytes(),
            generation_i64(job),
            job.claim_id.as_bytes(),
            defer_until.is_some(),
        ],
    )?;
    require_claim_update(changed)
}

/// Reconcile the durable job row after a manual `memory_consolidate` produced
/// the page out-of-band from the automatic SessionEnd worker.
///
/// A manual consolidate writes the page directly through the consolidator and
/// never touches this queue, so the session's job row can sit in a terminal
/// `failed` (or `pending`/`superseded`) state for a session that is, in fact,
/// consolidated — a two-sources-of-truth inconsistency the operator sees. This
/// flips those rows to `completed`.
///
/// It deliberately never touches a `running` row: that state is an active
/// worker lease, and stomping it would violate the single-writer/collaboration
/// invariants (a live automatic attempt must finish and settle its own row
/// through the claim-guarded `complete`/`fail`). `completed` rows are already
/// consistent and left untouched. Unlike `complete`/`fail`, this is not
/// claim-guarded: it is a session-scoped reconcile, not a lease transition.
///
/// Returns the number of job rows updated (0 when there was no job, or the only
/// row was already `completed` or `running`).
pub fn reconcile_session_consolidation_completed(
    conn: &mut Connection,
    session_id: SessionId,
) -> StoreResult<usize> {
    let now = Timestamp::now().as_microsecond();
    let changed = conn.execute(
        "UPDATE session_consolidation_jobs \
         SET state = 'completed', completed_at = ?1, claim_id = NULL, last_error = NULL \
         WHERE session_id = ?2 AND state IN ('failed', 'pending', 'superseded')",
        params![now, session_id.as_bytes()],
    )?;
    Ok(changed)
}

/// Passively requeue a bounded batch of transport-unreachable consolidation
/// jobs once a real provider call succeeds.
///
/// Resets `state = 'pending'` and `next_attempt_at = now` for up to `limit`
/// jobs whose `last_error` records a direct provider or fallback chain
/// transport outage,
/// whose `attempts < TRANSPORT_RECOVERY_MAX_ATTEMPTS`, and that are either
/// `failed` (e.g. from an earlier attempt cap) or `pending` in slow outage
/// backoff (`next_attempt_at > now`). Jobs superseded by a newer generation,
/// jobs at the hard attempt cap, non-transport failures, and live `running`
/// leases are never touched.
pub fn requeue_transport_failed(
    conn: &mut Connection,
    now: i64,
    limit: usize,
) -> StoreResult<usize> {
    if limit == 0 {
        return Ok(0);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let candidates: Vec<(Vec<u8>, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT job.session_id, job.generation \
             FROM session_consolidation_jobs job \
             WHERE job.last_error IN (?1, ?2) \
               AND job.attempts < ?3 \
               AND (job.state = 'failed' OR (job.state = 'pending' AND job.next_attempt_at > ?4)) \
               AND NOT EXISTS ( \
                   SELECT 1 FROM session_consolidation_jobs newer \
                   WHERE newer.session_id = job.session_id \
                     AND newer.generation > job.generation \
               ) \
             ORDER BY job.requested_at ASC, job.generation ASC \
             LIMIT ?5",
        )?;
        stmt.query_map(
            params![
                TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR,
                FALLBACK_TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR,
                i64::from(TRANSPORT_RECOVERY_MAX_ATTEMPTS),
                now,
                i64::try_from(limit).unwrap_or(i64::MAX),
            ],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?)),
        )?
        .collect::<Result<Vec<_>, _>>()?
    };

    let mut requeued = 0usize;
    for (session_id, generation) in candidates {
        let changed = tx.execute(
            "UPDATE session_consolidation_jobs \
             SET state = 'pending', \
                 next_attempt_at = ?1, \
                 started_at = NULL, \
                 completed_at = NULL, \
                 claim_id = NULL \
             WHERE session_id = ?2 AND generation = ?3 \
               AND last_error IN (?4, ?5) \
               AND attempts < ?6 \
               AND (state = 'failed' OR (state = 'pending' AND next_attempt_at > ?1))",
            params![
                now,
                session_id,
                generation,
                TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR,
                FALLBACK_TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR,
                i64::from(TRANSPORT_RECOVERY_MAX_ATTEMPTS),
            ],
        )?;
        requeued = requeued.saturating_add(changed);
    }
    tx.commit()?;
    Ok(requeued)
}

fn stale_claim() -> StoreError {
    StoreError::InvalidState("session consolidation claim is no longer active".into())
}

fn require_claim_update(changed: usize) -> StoreResult<()> {
    if changed == 1 {
        Ok(())
    } else {
        Err(stale_claim())
    }
}

fn generation_i64(job: &SessionConsolidationJob) -> i64 {
    i64::try_from(job.generation).unwrap_or(i64::MAX)
}

fn truncate_error(error: &str) -> String {
    error.chars().take(1_024).collect()
}

fn parse_session_id(bytes: &[u8]) -> StoreResult<SessionId> {
    SessionId::from_slice(bytes).map_err(|error| StoreError::MalformedRecord(error.to_string()))
}

fn parse_workspace_id(bytes: &[u8]) -> StoreResult<WorkspaceId> {
    WorkspaceId::from_slice(bytes).map_err(|error| StoreError::MalformedRecord(error.to_string()))
}

fn parse_project_id(bytes: &[u8]) -> StoreResult<ProjectId> {
    ProjectId::from_slice(bytes).map_err(|error| StoreError::MalformedRecord(error.to_string()))
}

#[cfg(test)]
mod tests {
    use ai_memory_core::{
        AgentKind, NewObservation, NewSession, ObservationKind, Sanitized, Sanitizer,
    };

    use super::*;
    use crate::Store;

    async fn open_session() -> (tempfile::TempDir, Store, WorkspaceId, ProjectId, SessionId) {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace_id = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project_id = store
            .writer
            .get_or_create_project(workspace_id, "project", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id,
                project_id,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        insert_observation(&store, workspace_id, project_id, session_id).await;
        (tmp, store, workspace_id, project_id, session_id)
    }

    async fn ended_session() -> (tempfile::TempDir, Store, WorkspaceId, ProjectId, SessionId) {
        let (tmp, store, workspace_id, project_id, session_id) = open_session().await;
        store.writer.end_session(session_id, None).await.unwrap();
        (tmp, store, workspace_id, project_id, session_id)
    }

    async fn insert_observation(
        store: &Store,
        workspace_id: WorkspaceId,
        project_id: ProjectId,
        session_id: SessionId,
    ) {
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id,
                    project_id,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "prompt".into(),
                    body: "continue".into(),
                    importance: 8,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::default(),
            ))
            .await
            .unwrap();
    }

    /// The duplicate-reply probe runs on hook ingest. Left to the planner it
    /// walks the project index from the session's last prompt or tool call,
    /// which is every newer row of the project when the reply comes late.
    #[tokio::test]
    async fn late_reply_probe_names_the_session_index() {
        let (_tmp, store, workspace_id, project_id, session_id) = ended_session().await;
        let mut conn = Connection::open(store.db_path()).unwrap();
        conn.execute_batch("DROP INDEX idx_observations_session;")
            .unwrap();
        let tx = conn.transaction().unwrap();
        let reply = NewObservation {
            occurred_at: None,
            session_id,
            workspace_id,
            project_id,
            kind: ObservationKind::Stop,
            extension: None,
            source_event: None,
            title: "stop".into(),
            body: "late answer".into(),
            importance: 5,
            file_path: None,
            trust_class: None,
        };
        let error = refresh_late_reply(&tx, &reply, ObservationId::new(), 1, 0)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("no such index: idx_observations_session"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn checkpoint_enqueue_inserts_a_job_for_an_open_session() {
        let (_tmp, store, workspace_id, project_id, session_id) = open_session().await;
        assert!(
            store
                .writer
                .enqueue_session_checkpoint(workspace_id, project_id, session_id)
                .await
                .unwrap()
        );
        assert!(
            !store
                .writer
                .enqueue_session_checkpoint(workspace_id, project_id, session_id)
                .await
                .unwrap(),
            "the same open-session generation must be idempotent"
        );
        let now = Timestamp::now().as_microsecond();
        let job = store
            .writer
            .claim_session_consolidation(now, now - 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.session_id(), session_id);
        assert_eq!(job.generation(), 1);
        store
            .writer
            .complete_session_consolidation(job)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn checkpoint_enqueue_queues_a_resumed_sessions_new_generation() {
        let (_tmp, store, workspace_id, project_id, session_id) = ended_session().await;
        // SessionEnd already queued this generation; a checkpoint of the same
        // generation adds nothing.
        assert!(
            store
                .writer
                .enqueue_session_consolidation(workspace_id, project_id, session_id)
                .await
                .unwrap()
        );
        assert!(
            !store
                .writer
                .enqueue_session_checkpoint(workspace_id, project_id, session_id)
                .await
                .unwrap(),
            "the same generation is queued once"
        );
        // The session resumes (it keeps ended_at) and compacts: the checkpoint
        // replaced the page with the rule-based one, so its rewrite must queue.
        insert_observation(&store, workspace_id, project_id, session_id).await;
        assert!(
            store
                .writer
                .enqueue_session_checkpoint(workspace_id, project_id, session_id)
                .await
                .unwrap(),
            "a checkpoint on a resumed session queues its new generation"
        );
    }

    #[tokio::test]
    async fn session_end_enqueue_still_refuses_an_open_session() {
        let (_tmp, store, workspace_id, project_id, session_id) = open_session().await;
        assert!(
            !store
                .writer
                .enqueue_session_consolidation(workspace_id, project_id, session_id)
                .await
                .unwrap(),
            "SessionEnd enqueue must still require ended_at"
        );
    }

    #[tokio::test]
    async fn session_end_enqueue_supersedes_a_pending_checkpoint() {
        let (_tmp, store, workspace_id, project_id, session_id) = open_session().await;
        assert!(
            store
                .writer
                .enqueue_session_checkpoint(workspace_id, project_id, session_id)
                .await
                .unwrap()
        );
        insert_observation(&store, workspace_id, project_id, session_id).await;
        store.writer.end_session(session_id, None).await.unwrap();
        assert!(
            store
                .writer
                .enqueue_session_consolidation(workspace_id, project_id, session_id)
                .await
                .unwrap()
        );
        let now = Timestamp::now().as_microsecond();
        let job = store
            .writer
            .claim_session_consolidation(now, now - 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.generation(), 2, "the SessionEnd generation must run");
        store
            .writer
            .complete_session_consolidation(job)
            .await
            .unwrap();
        assert!(
            store
                .writer
                .claim_session_consolidation(now, now - 1)
                .await
                .unwrap()
                .is_none(),
            "the pending checkpoint must have been superseded"
        );
    }

    /// Without the SessionEnd opt-in nothing supersedes a pending checkpoint,
    /// so it still runs once after the end and rewrites the whole session.
    #[tokio::test]
    async fn pending_checkpoint_survives_an_end_without_the_session_end_opt_in() {
        let (_tmp, store, workspace_id, project_id, session_id) = open_session().await;
        assert!(
            store
                .writer
                .enqueue_session_checkpoint(workspace_id, project_id, session_id)
                .await
                .unwrap()
        );
        insert_observation(&store, workspace_id, project_id, session_id).await;
        store.writer.end_session(session_id, None).await.unwrap();

        let now = Timestamp::now().as_microsecond();
        let job = store
            .writer
            .claim_session_consolidation(now, now - 1)
            .await
            .unwrap()
            .expect("the checkpoint must still be claimable after the end");
        assert_eq!(job.generation(), 1);
        store
            .writer
            .complete_session_consolidation(job)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn queue_is_idempotent_per_observation_generation() {
        let (_tmp, store, workspace_id, project_id, session_id) = ended_session().await;
        assert!(
            store
                .writer
                .enqueue_session_consolidation(workspace_id, project_id, session_id)
                .await
                .unwrap()
        );
        assert!(
            !store
                .writer
                .enqueue_session_consolidation(workspace_id, project_id, session_id)
                .await
                .unwrap()
        );

        let now = Timestamp::now().as_microsecond();
        let job = store
            .writer
            .claim_session_consolidation(now, now - 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.session_id(), session_id);
        assert_eq!(job.generation(), 1);
        assert_eq!(job.attempts(), 1);
        store
            .writer
            .complete_session_consolidation(job)
            .await
            .unwrap();
        assert!(
            store
                .writer
                .claim_session_consolidation(now, now - 1)
                .await
                .unwrap()
                .is_none()
        );

        insert_observation(&store, workspace_id, project_id, session_id).await;
        store.writer.end_session(session_id, None).await.unwrap();
        assert!(
            store
                .writer
                .enqueue_session_consolidation(workspace_id, project_id, session_id)
                .await
                .unwrap(),
            "resumed work creates a new immutable generation"
        );
        let job = store
            .writer
            .claim_session_consolidation(Timestamp::now().as_microsecond(), now - 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.generation(), 2);
    }

    #[tokio::test]
    async fn failed_claim_retries_and_graceful_release_does_not_spend_attempt() {
        let (_tmp, store, workspace_id, project_id, session_id) = ended_session().await;
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();
        let now = Timestamp::now().as_microsecond();
        let first = store
            .writer
            .claim_session_consolidation(now, now - 1)
            .await
            .unwrap()
            .unwrap();
        store
            .writer
            .fail_session_consolidation(first, "provider unavailable".into(), Some(now + 100))
            .await
            .unwrap();
        assert!(
            store
                .writer
                .claim_session_consolidation(now + 99, now - 1)
                .await
                .unwrap()
                .is_none()
        );
        let second = store
            .writer
            .claim_session_consolidation(now + 100, now - 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.attempts(), 2);
        store
            .writer
            .release_session_consolidation(second)
            .await
            .unwrap();
        let reclaim_at = Timestamp::now().as_microsecond() + 100;
        let reclaimed = store
            .writer
            .claim_session_consolidation(reclaim_at, now - 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reclaimed.attempts(), 2);
    }

    #[tokio::test]
    async fn newer_generation_supersedes_older_pending_work() {
        let (_tmp, store, workspace_id, project_id, session_id) = ended_session().await;
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();
        insert_observation(&store, workspace_id, project_id, session_id).await;
        store.writer.end_session(session_id, None).await.unwrap();
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();

        let now = Timestamp::now().as_microsecond();
        let latest = store
            .writer
            .claim_session_consolidation(now, now - 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.generation(), 2);
        store
            .writer
            .complete_session_consolidation(latest)
            .await
            .unwrap();
        assert!(
            store
                .writer
                .claim_session_consolidation(now, now - 1)
                .await
                .unwrap()
                .is_none(),
            "the superseded first generation must not run"
        );
    }

    #[tokio::test]
    async fn expired_lease_rejects_completion_from_the_old_claim() {
        let (_tmp, store, workspace_id, project_id, session_id) = ended_session().await;
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();
        let now = Timestamp::now().as_microsecond();
        let first = store
            .writer
            .claim_session_consolidation(now, now - 1)
            .await
            .unwrap()
            .unwrap();
        let second = store
            .writer
            .claim_session_consolidation(now + 100, now)
            .await
            .unwrap()
            .unwrap();
        assert!(
            store
                .writer
                .complete_session_consolidation(first)
                .await
                .is_err(),
            "an expired claim must not complete its replacement's lease"
        );
        assert_eq!(second.attempts(), 1);
        store
            .writer
            .release_session_consolidation(second)
            .await
            .unwrap();
        let reclaimed = store
            .writer
            .claim_session_consolidation(Timestamp::now().as_microsecond() + 100, now - 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            reclaimed.attempts(),
            2,
            "release after a recovered lease must retain the original attempt count"
        );
        store
            .writer
            .complete_session_consolidation(reclaimed)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn manual_reconcile_completes_a_terminally_failed_job() {
        let (_tmp, store, workspace_id, project_id, session_id) = ended_session().await;
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();
        let now = Timestamp::now().as_microsecond();
        // Drive the job to terminal `failed`: spend every attempt but the last
        // with a scheduled retry, then fail the final attempt with no retry.
        for _ in 1..SESSION_CONSOLIDATION_MAX_ATTEMPTS {
            let job = store
                .writer
                .claim_session_consolidation(now, now - 1)
                .await
                .unwrap()
                .unwrap();
            store
                .writer
                .fail_session_consolidation(job, "retry".into(), Some(now))
                .await
                .unwrap();
        }
        let terminal = store
            .writer
            .claim_session_consolidation(now, now - 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(terminal.attempts(), SESSION_CONSOLIDATION_MAX_ATTEMPTS);
        store
            .writer
            .fail_session_consolidation(terminal, "terminal".into(), None)
            .await
            .unwrap();
        // A terminally failed job is never re-claimed by the worker.
        assert!(
            store
                .writer
                .claim_session_consolidation(now + 1_000, now - 1)
                .await
                .unwrap()
                .is_none(),
            "a terminally failed job must not be re-claimed"
        );

        // The manual reconcile flips the terminal row to `completed`.
        let updated = store
            .writer
            .reconcile_session_consolidation_completed(session_id)
            .await
            .unwrap();
        assert_eq!(updated, 1, "the failed job row must be reconciled");
        assert!(
            store
                .writer
                .claim_session_consolidation(now + 1_000, now - 1)
                .await
                .unwrap()
                .is_none(),
            "a reconciled job stays completed and is never re-claimed"
        );
    }

    #[tokio::test]
    async fn manual_reconcile_leaves_a_live_running_lease_intact() {
        // Invariant #16 / #2 guard: a manual reconcile must never stomp a live
        // worker lease. This control fails if the reconcile WHERE clause is
        // widened to touch `state = 'running'`.
        let (_tmp, store, workspace_id, project_id, session_id) = ended_session().await;
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();
        let now = Timestamp::now().as_microsecond();
        let leased = store
            .writer
            .claim_session_consolidation(now, now - 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(leased.attempts(), 1);

        // Reconcile while the automatic worker holds the lease: it must not
        // touch the `running` row.
        let updated = store
            .writer
            .reconcile_session_consolidation_completed(session_id)
            .await
            .unwrap();
        assert_eq!(
            updated, 0,
            "a live running lease must be left intact by the reconcile"
        );

        // The lease is still valid: its own claim-guarded completion succeeds,
        // proving the reconcile did not clear claim_id or change its state.
        store
            .writer
            .complete_session_consolidation(leased)
            .await
            .expect("the untouched lease must still complete through its own claim");
    }

    #[tokio::test]
    async fn expired_final_attempt_replays_without_spending_an_extra_attempt() {
        let (_tmp, store, workspace_id, project_id, session_id) = ended_session().await;
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();
        let now = Timestamp::now().as_microsecond();
        for expected_attempt in 1..SESSION_CONSOLIDATION_MAX_ATTEMPTS {
            let job = store
                .writer
                .claim_session_consolidation(now, now - 1)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(job.attempts(), expected_attempt);
            store
                .writer
                .fail_session_consolidation(job, "retry".into(), Some(now))
                .await
                .unwrap();
        }
        let final_claim = store
            .writer
            .claim_session_consolidation(now, now - 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(final_claim.attempts(), SESSION_CONSOLIDATION_MAX_ATTEMPTS);

        let recovered = store
            .writer
            .claim_session_consolidation(now + 1, now)
            .await
            .unwrap()
            .expect("a crashed final attempt must be recovered from its expired lease");
        assert_eq!(recovered.attempts(), SESSION_CONSOLIDATION_MAX_ATTEMPTS);
        store
            .writer
            .fail_session_consolidation(recovered, "terminal".into(), None)
            .await
            .unwrap();
    }

    async fn add_ended_session(
        store: &Store,
        workspace_id: WorkspaceId,
        project_id: ProjectId,
    ) -> SessionId {
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id,
                project_id,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        insert_observation(store, workspace_id, project_id, session_id).await;
        store.writer.end_session(session_id, None).await.unwrap();
        session_id
    }

    fn job_state_and_attempts(store: &Store, session_id: SessionId) -> (String, u32, i64) {
        let db = Connection::open(store.db_path()).unwrap();
        db.query_row(
            "SELECT state, attempts, next_attempt_at \
             FROM session_consolidation_jobs WHERE session_id = ?1",
            params![session_id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn transport_unreachable_failure_retries_past_standard_cap_up_to_recovery_cap() {
        check_transport_retry_budget(TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR).await;
    }

    #[tokio::test]
    async fn fallback_transport_unreachable_failure_uses_the_same_retry_budget() {
        check_transport_retry_budget(FALLBACK_TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR).await;
    }

    async fn check_transport_retry_budget(error: &str) {
        let (_tmp, store, workspace_id, project_id, session_id) = ended_session().await;
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();
        let now = Timestamp::now().as_microsecond();

        for expected_attempt in 1..TRANSPORT_RECOVERY_MAX_ATTEMPTS {
            let job = store
                .writer
                .claim_session_consolidation(now, now - 1)
                .await
                .unwrap()
                .expect("transport-unreachable job must stay claimable below recovery cap");
            assert_eq!(job.attempts(), expected_attempt);
            store
                .writer
                .fail_session_consolidation(job, error.into(), Some(now))
                .await
                .unwrap();
            let (state, attempts, _) = job_state_and_attempts(&store, session_id);
            assert_eq!(state, "pending");
            assert_eq!(attempts, expected_attempt);
        }

        let final_claim = store
            .writer
            .claim_session_consolidation(now, now - 1)
            .await
            .unwrap()
            .expect("the final recovery attempt must still be claimable");
        assert_eq!(final_claim.attempts(), TRANSPORT_RECOVERY_MAX_ATTEMPTS);
        store
            .writer
            .fail_session_consolidation(final_claim, error.into(), Some(now))
            .await
            .unwrap();

        let (state, attempts, _) = job_state_and_attempts(&store, session_id);
        assert_eq!(state, "failed");
        assert_eq!(attempts, TRANSPORT_RECOVERY_MAX_ATTEMPTS);
        assert!(
            store
                .writer
                .claim_session_consolidation(now + 1_000, now - 1)
                .await
                .unwrap()
                .is_none(),
            "a transport-failed job at the hard cap must not be re-claimed"
        );
    }

    #[tokio::test]
    async fn reclaimed_final_attempt_can_resume_after_graceful_release() {
        let (_tmp, store, workspace_id, project_id, session_id) = ended_session().await;
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();
        let now = Timestamp::now().as_microsecond();
        let cap = TRANSPORT_RECOVERY_MAX_ATTEMPTS;
        for expected_attempt in 1..cap {
            let job = store
                .writer
                .claim_session_consolidation(now, now - 1)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(job.attempts(), expected_attempt);
            store
                .writer
                .fail_session_consolidation(
                    job,
                    TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR.into(),
                    Some(now),
                )
                .await
                .unwrap();
        }

        let final_claim = store
            .writer
            .claim_session_consolidation(now, now - 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(final_claim.attempts(), cap);
        let recovered = store
            .writer
            .claim_session_consolidation(now + 1, now)
            .await
            .unwrap()
            .expect("an expired final lease can be recovered");
        assert_eq!(recovered.attempts(), cap);
        store
            .writer
            .release_session_consolidation(recovered)
            .await
            .unwrap();

        let (state, attempts, due) = job_state_and_attempts(&store, session_id);
        assert_eq!((state.as_str(), attempts), ("pending", cap));
        assert!(
            store
                .writer
                .claim_session_consolidation(due - 1, due - 1)
                .await
                .unwrap()
                .is_none(),
            "a released continuation still respects its due time"
        );
        let continuation = store
            .writer
            .claim_session_consolidation(due, due - 1)
            .await
            .unwrap()
            .expect("graceful release must leave the interrupted final attempt claimable");
        assert_eq!(continuation.attempts(), cap);

        store
            .writer
            .release_session_consolidation(continuation)
            .await
            .unwrap();
        let (state, attempts, due) = job_state_and_attempts(&store, session_id);
        assert_eq!((state.as_str(), attempts), ("pending", cap));
        let resumed = store
            .writer
            .claim_session_consolidation(due, due - 1)
            .await
            .unwrap()
            .expect("another shutdown must leave the same attempt claimable");
        assert_eq!(resumed.attempts(), cap);
        store
            .writer
            .fail_session_consolidation(
                resumed,
                TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR.into(),
                Some(due),
            )
            .await
            .unwrap();
        let (state, attempts, _) = job_state_and_attempts(&store, session_id);
        assert_eq!((state.as_str(), attempts), ("failed", cap));
        assert!(
            store
                .writer
                .claim_session_consolidation(due + 1, due)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn non_transport_failure_still_terminates_at_standard_attempt_cap() {
        let (_tmp, store, workspace_id, project_id, session_id) = ended_session().await;
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();
        let now = Timestamp::now().as_microsecond();

        for expected_attempt in 1..=SESSION_CONSOLIDATION_MAX_ATTEMPTS {
            let job = store
                .writer
                .claim_session_consolidation(now, now - 1)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(job.attempts(), expected_attempt);
            store
                .writer
                .fail_session_consolidation(
                    job,
                    "consolidation failed: class=provider status=503".into(),
                    Some(now),
                )
                .await
                .unwrap();
        }

        let (state, attempts, _) = job_state_and_attempts(&store, session_id);
        assert_eq!(state, "failed");
        assert_eq!(attempts, SESSION_CONSOLIDATION_MAX_ATTEMPTS);
        assert!(
            store
                .writer
                .claim_session_consolidation(now + 1_000, now - 1)
                .await
                .unwrap()
                .is_none(),
            "non-transport transient failures must still stop at SESSION_CONSOLIDATION_MAX_ATTEMPTS"
        );
    }

    #[tokio::test]
    async fn requeue_transport_failed_respects_limit_error_filter_and_hard_cap() {
        let (_tmp, store, workspace_id, project_id, failed_a) = ended_session().await;
        let failed_b = add_ended_session(&store, workspace_id, project_id).await;
        let failed_c = add_ended_session(&store, workspace_id, project_id).await;
        let capped = add_ended_session(&store, workspace_id, project_id).await;
        let terminal_400 = add_ended_session(&store, workspace_id, project_id).await;
        let failed_503 = add_ended_session(&store, workspace_id, project_id).await;
        let slow_pending = add_ended_session(&store, workspace_id, project_id).await;

        for sid in [
            failed_a,
            failed_b,
            failed_c,
            capped,
            terminal_400,
            failed_503,
            slow_pending,
        ] {
            store
                .writer
                .enqueue_session_consolidation(workspace_id, project_id, sid)
                .await
                .unwrap();
        }

        let now = Timestamp::now().as_microsecond();
        let future = now + 3_600_000_000;
        {
            let db = Connection::open(store.db_path()).unwrap();
            // Simulate jobs that exhausted the old 5-attempt cap during an outage.
            for sid in [failed_a, failed_b, failed_c] {
                db.execute(
                    "UPDATE session_consolidation_jobs \
                     SET state = 'failed', attempts = ?1, completed_at = ?2, \
                         next_attempt_at = ?2, last_error = ?3 \
                     WHERE session_id = ?4",
                    params![
                        i64::from(SESSION_CONSOLIDATION_MAX_ATTEMPTS),
                        now - 10_000,
                        TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR,
                        sid.as_bytes(),
                    ],
                )
                .unwrap();
            }
            // Transport-failed job already at the hard cap: must never be requeued.
            db.execute(
                "UPDATE session_consolidation_jobs \
                 SET state = 'failed', attempts = ?1, completed_at = ?2, \
                     next_attempt_at = ?2, last_error = ?3 \
                 WHERE session_id = ?4",
                params![
                    i64::from(TRANSPORT_RECOVERY_MAX_ATTEMPTS),
                    now - 10_000,
                    TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR,
                    capped.as_bytes(),
                ],
            )
            .unwrap();
            // Non-transport terminal 400 failure: must never be requeued.
            db.execute(
                "UPDATE session_consolidation_jobs \
                 SET state = 'failed', attempts = 1, completed_at = ?1, \
                     next_attempt_at = ?1, last_error = 'consolidation failed: class=provider status=400' \
                 WHERE session_id = ?2",
                params![now - 10_000, terminal_400.as_bytes()],
            )
            .unwrap();
            // Non-transport 503 failure past cap: must never be requeued.
            db.execute(
                "UPDATE session_consolidation_jobs \
                 SET state = 'failed', attempts = ?1, completed_at = ?2, \
                     next_attempt_at = ?2, last_error = 'consolidation failed: class=provider status=503' \
                 WHERE session_id = ?3",
                params![
                    i64::from(SESSION_CONSOLIDATION_MAX_ATTEMPTS),
                    now - 10_000,
                    failed_503.as_bytes(),
                ],
            )
            .unwrap();
            // Slow outage backoff pending job: expedited to `now` on recovery.
            db.execute(
                "UPDATE session_consolidation_jobs \
                 SET state = 'pending', attempts = 6, next_attempt_at = ?1, \
                     last_error = ?2 \
                 WHERE session_id = ?3",
                params![
                    future,
                    FALLBACK_TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR,
                    slow_pending.as_bytes(),
                ],
            )
            .unwrap();
        }

        // First call is bounded to limit = 2.
        let first_batch = store
            .writer
            .requeue_transport_failed_session_consolidations(now, 2)
            .await
            .unwrap();
        assert_eq!(first_batch, 2, "requeue must respect the per-call limit");

        // Second call picks up the remaining 2 eligible jobs (1 failed + 1 delayed pending).
        let second_batch = store
            .writer
            .requeue_transport_failed_session_consolidations(now, 10)
            .await
            .unwrap();
        assert_eq!(second_batch, 2);

        // Third call is a no-op: all eligible jobs are already pending & due.
        let third_batch = store
            .writer
            .requeue_transport_failed_session_consolidations(now, 10)
            .await
            .unwrap();
        assert_eq!(third_batch, 0);

        for sid in [failed_a, failed_b, failed_c, slow_pending] {
            let (state, _, next_attempt_at) = job_state_and_attempts(&store, sid);
            assert_eq!(state, "pending");
            assert_eq!(next_attempt_at, now);
        }
        for sid in [capped, terminal_400, failed_503] {
            let (state, _, _) = job_state_and_attempts(&store, sid);
            assert_eq!(
                state, "failed",
                "capped and non-transport failed jobs must remain untouched"
            );
        }
    }

    async fn enqueue_ended_session_at(
        store: &Store,
        workspace_id: WorkspaceId,
        project_id: ProjectId,
        requested_at: i64,
    ) -> SessionId {
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id,
                project_id,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        insert_observation(store, workspace_id, project_id, session_id).await;
        store.writer.end_session(session_id, None).await.unwrap();
        assert!(
            store
                .writer
                .enqueue_session_consolidation(workspace_id, project_id, session_id)
                .await
                .unwrap()
        );
        let db = Connection::open(store.db_path()).unwrap();
        db.execute(
            "UPDATE session_consolidation_jobs \
             SET requested_at = ?1, next_attempt_at = ?1 \
             WHERE session_id = ?2",
            params![requested_at, session_id.as_bytes()],
        )
        .unwrap();
        session_id
    }

    #[test]
    fn claim_next_work_grows_linearly_with_one_projects_backlog_and_history() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let steps = |jobs_per_state: i64| {
            let mut conn = Connection::open_in_memory().unwrap();
            crate::migrations::run(&mut conn).unwrap();
            let ws = crate::ops::get_or_create_workspace(&mut conn, "default").unwrap();
            let busy = crate::ops::get_or_create_project(&mut conn, &ws, "busy", None).unwrap();
            let peer = crate::ops::get_or_create_project(&mut conn, &ws, "peer", None).unwrap();
            let busy_jobs = jobs_per_state * 2;
            conn.execute(
                "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n + 1 FROM seq WHERE n <= ?4) \
                 INSERT INTO sessions (id, workspace_id, project_id, agent_kind, started_at, ended_at) \
                 SELECT randomblob(16), ?1, CASE WHEN n <= ?4 THEN ?2 ELSE ?3 END, \
                        'codex', n, n FROM seq",
                params![ws.as_bytes(), busy.as_bytes(), peer.as_bytes(), busy_jobs],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session_consolidation_jobs \
                    (session_id, workspace_id, project_id, generation, state, requested_at, \
                     next_attempt_at, started_at, completed_at, attempts) \
                 SELECT id, workspace_id, project_id, 1, \
                        CASE WHEN ended_at <= ?1 THEN 'completed' ELSE 'pending' END, \
                        ended_at, ended_at, CASE WHEN ended_at <= ?1 THEN ended_at END, \
                        CASE WHEN ended_at <= ?1 THEN ended_at END, ended_at <= ?1 \
                 FROM sessions",
                [jobs_per_state],
            )
            .unwrap();

            let steps = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&steps);
            conn.progress_handler(
                1,
                Some(move || {
                    counted.fetch_add(1, Ordering::Relaxed);
                    false
                }),
            )
            .unwrap();
            let job = claim_next(&mut conn, busy_jobs + 1, 0).unwrap().unwrap();
            assert_eq!(job.project_id(), peer);
            steps.load(Ordering::Relaxed)
        };

        let small = steps(250);
        let large = steps(500);
        println!("SQLite work for 250 and 500 jobs per state: {small} -> {large} VM steps");
        assert!(
            large < 3 * small,
            "doubling history and the backlog must not triple claim work: {small} -> {large} VM steps"
        );
    }

    /// Multi-project round-robin anti-starvation: a 5-session backfill in
    /// Project A (`requested_at = 1..=5`) must not starve Project B's newly
    /// ended sessions (`requested_at = 6..=7`), under both advancing wall-clock
    /// `now` and same-microsecond constant `now`.
    #[tokio::test]
    async fn claim_next_round_robins_fairly_across_projects_under_advancing_and_constant_now() {
        for advance_clock in [true, false] {
            let tmp = tempfile::TempDir::new().unwrap();
            let store = Store::open(tmp.path()).unwrap();
            let workspace_id = store
                .writer
                .get_or_create_workspace("default")
                .await
                .unwrap();
            let project_a = store
                .writer
                .get_or_create_project(workspace_id, "project-a", None)
                .await
                .unwrap();
            let project_b = store
                .writer
                .get_or_create_project(workspace_id, "project-b", None)
                .await
                .unwrap();

            let mut a_sessions = Vec::new();
            for req_at in 1..=5 {
                a_sessions
                    .push(enqueue_ended_session_at(&store, workspace_id, project_a, req_at).await);
            }
            let mut b_sessions = Vec::new();
            for req_at in 6..=7 {
                b_sessions
                    .push(enqueue_ended_session_at(&store, workspace_id, project_b, req_at).await);
            }

            let expected = [
                a_sessions[0],
                b_sessions[0],
                a_sessions[1],
                b_sessions[1],
                a_sessions[2],
                a_sessions[3],
                a_sessions[4],
            ];

            let mut claimed = Vec::new();
            let base_now = 1_000_i64;
            for step in 0..expected.len() {
                let now = if advance_clock {
                    base_now + i64::try_from(step).unwrap()
                } else {
                    base_now
                };
                let job = store
                    .writer
                    .claim_session_consolidation(now, 0)
                    .await
                    .unwrap()
                    .expect("expected eligible job");
                claimed.push(job.session_id());
                store
                    .writer
                    .complete_session_consolidation(job)
                    .await
                    .unwrap();
            }
            assert_eq!(
                claimed, expected,
                "advance_clock={advance_clock}: expected fair A1,B1,A2,B2,A3,A4,A5 round-robin"
            );
            assert!(
                store
                    .writer
                    .claim_session_consolidation(base_now + 100, 0)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    /// Two deferred jobs must not take turns ahead of a third one, whether they
    /// share its project or live in projects that never finished any work.
    #[tokio::test]
    async fn a_deferred_job_goes_behind_the_other_due_jobs() {
        for projects in [[0, 0, 0], [0, 1, 2]] {
            let tmp = tempfile::TempDir::new().unwrap();
            let store = Store::open(tmp.path()).unwrap();
            let writer = &store.writer;
            let workspace = writer.get_or_create_workspace("default").await.unwrap();
            let mut ids = Vec::new();
            for name in ["a", "b", "c"] {
                let project = writer.get_or_create_project(workspace, name, None).await;
                ids.push(project.unwrap());
            }
            let claim = async |now| {
                let job = writer.claim_session_consolidation(now, 0).await.unwrap();
                job.expect("a due job")
            };
            // The waiting job's project already has a finished one.
            enqueue_ended_session_at(&store, workspace, ids[projects[2]], 1).await;
            let done = claim(1).await;
            writer.complete_session_consolidation(done).await.unwrap();

            let mut sessions = Vec::new();
            for (project, requested_at) in projects.into_iter().zip(2..) {
                let project = ids[project];
                sessions
                    .push(enqueue_ended_session_at(&store, workspace, project, requested_at).await);
            }
            for (session, now) in [(0, 10), (1, 20)] {
                let job = claim(now).await;
                assert_eq!(job.session_id(), sessions[session], "{projects:?}");
                writer
                    .defer_session_consolidation(job, now + 5)
                    .await
                    .unwrap();
            }
            assert_eq!(
                job_state_and_attempts(&store, sessions[0]),
                ("pending".to_owned(), 0, 15)
            );
            // All three are due. The one never tried goes first, then the
            // others in the order they came back.
            for session in [2, 0, 1] {
                let job = claim(30).await;
                assert_eq!(job.session_id(), sessions[session], "{projects:?}");
                assert_eq!(job.attempts(), 1);
                writer.complete_session_consolidation(job).await.unwrap();
            }
        }
    }
}
