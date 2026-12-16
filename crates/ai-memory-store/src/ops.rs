//! Mutating SQL operations executed on the writer thread.
//!
//! Each operation is one transaction. Calling them from anywhere other than
//! the writer thread would violate the single-writer invariant (see
//! [`crate::writer`]).

use std::collections::{BTreeSet, HashSet};

use ai_memory_core::{
    AgentKind, EntityId, HandoffAcceptance, HandoffId, IdentityKey, LinkTarget, MessageClaim,
    MessageId, NewAgentMessage, NewHandoff, NewObservation, NewPage, NewSession, NewSessionUsage,
    ObservationId, ObservationKind, OwnerFilter, PageEvidence, PageEvidenceKind, PageId, PagePath,
    ProjectId, SessionId, SourceObservations, TrustClass, WorkspaceId,
};

/// Summary returned by [`reorg_sessions`] and exposed via
/// [`crate::writer::WriterHandle::reorg_sessions`].
#[derive(Debug, Default, Clone)]
pub struct ReorgSummary {
    /// Sessions whose `project_id` was changed.
    pub sessions_moved: usize,
    /// Observations updated to match their session's new project.
    pub observations_updated: usize,
    /// `is_latest=1` pages marked `is_latest=0` (mash-up graveyard).
    pub pages_graveyarded: usize,
}

/// Result of atomically claiming a keyed hook observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IngestObservationOutcome {
    /// This delivery claimed the key and inserted the observation.
    Inserted(ObservationId),
    /// The observation exists, but downstream hook effects did not finish.
    ResumePending,
    /// The observation and downstream hook effects already completed.
    AlreadyComplete,
}

/// Unforgeable writer-issued session capability for hook follow-up mutations.
#[derive(Clone, Debug)]
pub struct AdmittedSession {
    session_id: SessionId,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    agent_kind: AgentKind,
    owner: Option<String>,
}
impl AdmittedSession {
    /// Persisted session identifier authorized by this guard.
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }
    /// Persisted workspace identifier authorized by this guard.
    pub fn workspace_id(&self) -> WorkspaceId {
        self.workspace_id
    }
    /// Persisted project identifier authorized by this guard.
    pub fn project_id(&self) -> ProjectId {
        self.project_id
    }
    /// Persisted agent kind authorized by this guard.
    pub fn agent_kind(&self) -> AgentKind {
        self.agent_kind
    }
    /// Persisted owner storage key, or `None` for a shared session.
    pub fn owner(&self) -> Option<&str> {
        self.owner.as_deref()
    }
}

/// Result of atomic hook admission.
#[derive(Clone, Debug)]
pub enum HookSessionAdmission {
    /// An ordinary observation was admitted for this persisted session.
    Observation {
        /// Writer-issued guard for the persisted session.
        session: AdmittedSession,
        /// Result of claiming and inserting the observation.
        ingest: IngestObservationOutcome,
    },
    /// A terminal event was admitted for a session that was still open.
    EndOpen {
        /// Writer-issued guard for the persisted session.
        session: AdmittedSession,
        /// Result of claiming and inserting the observation.
        ingest: IngestObservationOutcome,
    },
    /// A terminal event was admitted after new observations followed an end.
    ReEnd {
        /// Writer-issued guard for the persisted session.
        session: AdmittedSession,
        /// Result of claiming and inserting the observation.
        ingest: IngestObservationOutcome,
    },
    /// A terminal event was already fully represented by this persisted session.
    AlreadyEnded {
        /// Writer-issued guard for the persisted session.
        session: AdmittedSession,
    },
    /// A terminal event named no persisted session and created nothing.
    InvalidMissingEnd,
    /// A terminal event named a persisted session in a different scope and
    /// from a different or missing cwd, so it is not that session's end. A
    /// same-cwd end is admitted in the session's own scope instead. Mirrors
    /// the pre-guard `SessionEndDisposition::DropInvalid` arm.
    InvalidScopedEnd,
}
/// Result of conditionally ending a session whose persisted observations are
/// all lifecycle boundaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleOnlyEndOutcome {
    /// The session was still boundary-only inside the writer transaction.
    Ended {
        /// Startup handoff returned to the open pool, when one was claimed.
        reopened_handoff: Option<HandoffId>,
    },
    /// Substantive work arrived before the atomic end check.
    Substantive,
}

/// Summary returned by [`purge_project`] and exposed via
/// [`crate::writer::WriterHandle::purge_project`].
#[derive(Debug, Default, Clone)]
pub struct PurgeSummary {
    /// Human-readable `workspace/project` label. Set by the caller (writer
    /// only knows IDs); filled in by [`purge_project`] from its parameters.
    pub label: String,
    /// Distinct page paths that were present before the delete (all versions,
    /// not just `is_latest=1`). The admin handler uses this list to remove
    /// the corresponding files from the wiki directory.
    pub page_paths: Vec<String>,
    /// Number of `pages` rows deleted (all versions, not just latest).
    pub pages_deleted: u64,
    /// Number of `sessions` rows deleted.
    pub sessions_deleted: u64,
    /// Number of `observations` rows deleted.
    pub observations_deleted: u64,
    /// Number of `handoffs` rows deleted.
    pub handoffs_deleted: u64,
    /// Number of `page_embeddings` rows deleted (cascades through pages).
    pub embeddings_deleted: u64,
    /// `observations` rows belonging to a **different** project that are
    /// deleted anyway, collaterally, because `observations.session_id`
    /// carries `ON DELETE CASCADE` to `sessions` — a project's cascade does
    /// not check the observation's own `project_id`. This is the mirror of
    /// the incident this preview guards against: not "this scope holds more
    /// than it looks like", but "purging this scope also reaches into
    /// another one" (V01 `observations.session_id REFERENCES sessions(id)
    /// ON DELETE CASCADE`).
    pub collateral_observations_deleted: u64,
    /// `handoffs` rows belonging to a different project whose
    /// `from_session_id` or `accepted_by_session` is about to be set to
    /// `NULL` — not deleted, just orphaned from the session that authored or
    /// accepted them — because those columns are `ON DELETE SET NULL` to
    /// `sessions` (V02). The row and its text survive; only the link back to
    /// the purged project's session does not.
    pub collateral_handoffs_denulled: u64,
    /// Number of `workstreams` rows deleted. These cascade from `projects`,
    /// so a project that looks empty by page/session/observation count can
    /// still take a managed workstream — and its portable event ledger — down
    /// with it. Counted so the caller can say so out loud.
    pub workstreams_deleted: u64,
    /// Number of `managed_runs` rows deleted (cascades through workstreams).
    pub managed_runs_deleted: u64,
    /// Ids of the deleted workstreams. The admin layer uses these typed,
    /// pre-delete identifiers to remove `raw/workstreams/<id>/` after the SQL
    /// transaction commits and to report any filesystem partial failure.
    pub workstream_ids: Vec<String>,
    /// Whether the freed bytes were reclaimed (`VACUUM` ran). False for a
    /// plain logical delete.
    pub compacted: bool,
}
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

use crate::error::{StoreError, StoreResult};
use crate::fts_query::cjk_index_terms;

/// One embedding upsert requested by a backfill or embed command.
#[derive(Debug)]
pub struct EmbeddingWrite {
    /// Page receiving the embedding.
    pub page_id: PageId,
    /// Packed little-endian `f32` vector bytes.
    pub vector_bytes: Vec<u8>,
    /// Embedding provider name.
    pub provider: String,
    /// Embedding model name.
    pub model: String,
    /// Vector dimension.
    pub dim: u32,
}

/// Upsert a page by path, superseding any existing latest version when the
/// content (sha256 of body) has changed.
///
/// Returns the id of the page row that should now be considered current.
pub fn upsert_page(conn: &mut Connection, page: &NewPage) -> StoreResult<PageId> {
    upsert_page_with_lineage_mode(conn, page, false)
}

/// [`upsert_page`], capping any explicit `page.trust_class` against the path's
/// prior live, tombstoned, or deleted version so an unattributed MCP overwrite
/// or delete-then-recreate cannot escalate provenance.
pub fn upsert_page_non_escalating(conn: &mut Connection, page: &NewPage) -> StoreResult<PageId> {
    upsert_page_with_lineage_mode(conn, page, true)
}

fn upsert_page_with_lineage_mode(
    conn: &mut Connection,
    page: &NewPage,
    cap_to_prior_lineage: bool,
) -> StoreResult<PageId> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let result_id = upsert_page_in_tx(&tx, page, now, cap_to_prior_lineage)?;
    tx.commit()?;
    Ok(result_id)
}

/// Reindex or restore a page without reviving a purged session's summary.
/// The tombstone and any surviving manual version are checked in the upsert
/// transaction, so a directory walk's earlier snapshot cannot authorize a
/// write after a session purge. Explicit new page writes use `upsert_page`.
pub fn upsert_page_from_disk(conn: &mut Connection, page: &NewPage) -> StoreResult<PageId> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    check_page_restore_allowed(
        &tx,
        page.workspace_id,
        page.project_id,
        &page.path,
        &page.frontmatter_json,
    )?;
    let id = upsert_page_in_tx(&tx, page, now, false)?;
    tx.commit()?;
    Ok(id)
}

/// Restore a page from a git checkpoint, resolving its bounded `trust_class`
/// and checking session-purge tombstones inside the same writer transaction
/// (#2600).
pub fn upsert_restored_checkpoint_from_disk(
    conn: &mut Connection,
    page: &NewPage,
    checkpoint_frontmatter: &serde_json::Value,
) -> StoreResult<PageId> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    check_page_restore_allowed(
        &tx,
        page.workspace_id,
        page.project_id,
        &page.path,
        checkpoint_frontmatter,
    )?;
    let resolved_trust = resolve_checkpoint_trust_class(
        &tx,
        page.workspace_id,
        page.project_id,
        &page.path,
        checkpoint_frontmatter,
        &page.body,
    )?;
    let mut restored = page.clone();
    restored.trust_class = Some(resolved_trust);
    let id = upsert_page_in_tx(&tx, &restored, now, false)?;
    tx.commit()?;
    Ok(id)
}

/// Check the original page metadata against session-purge tombstones.
pub(crate) fn check_page_restore_allowed(
    conn: &Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    path: &PagePath,
    frontmatter: &serde_json::Value,
) -> StoreResult<()> {
    let session = path
        .as_str()
        .strip_prefix("sessions/")
        .and_then(|rest| rest.strip_suffix(".md"))
        .and_then(|id| id.parse::<SessionId>().ok());
    if let Some(session) = session {
        let session_text = session.to_string();
        let owns_file =
            frontmatter.get("session_id").and_then(|v| v.as_str()) == Some(session_text.as_str());
        // #866 keeps manual versions at this path. They may keep changing,
        // but absence of `session_id` alone is not permission to recreate a
        // deleted page: legacy summaries can lack that field too (#701).
        let blocked: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM purged_sessions \
                 WHERE workspace_id = ?1 AND project_id = ?2 AND session_id = ?3) \
               AND (?6 OR NOT EXISTS(SELECT 1 FROM pages \
                 WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?4 \
                   AND is_latest = 1 \
                   AND json_extract(frontmatter_json, '$.session_id') IS NOT ?5))",
            params![
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                session.as_bytes(),
                path.as_str(),
                session_text,
                owns_file
            ],
            |row| row.get(0),
        )?;
        if blocked {
            return Err(StoreError::SessionPurged(session_text));
        }
    }
    Ok(())
}

/// What a conditional page write requires of the current latest version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PagePrecondition {
    /// No latest version exists at the path: the write creates the page.
    Absent,
    /// The latest version at the path is this one.
    Latest(PageId),
}

/// The outcome of [`upsert_page_if`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionalUpsert {
    /// The precondition held and the page was written; the id is current.
    Upserted(PageId),
    /// The precondition did not hold and nothing was written.
    Mismatch {
        /// The latest version id at the path, `None` when there is none.
        current: Option<PageId>,
    },
}

/// The outcome of an atomic conditional page batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConditionalBatchUpsert {
    /// Every precondition held and all pages were written.
    Upserted(Vec<PageId>),
    /// One precondition did not hold, so no page was written.
    Mismatch {
        /// Index of the refused page in the caller's batch.
        index: usize,
        /// The latest version at that path, if one exists.
        current: Option<PageId>,
    },
}

/// [`upsert_page`] only when `precondition` holds, checked in the same
/// transaction as the write so no other writer can land in between.
pub fn upsert_page_if(
    conn: &mut Connection,
    page: &NewPage,
    precondition: PagePrecondition,
) -> StoreResult<ConditionalUpsert> {
    upsert_page_if_with_lineage_mode(conn, page, precondition, false)
}

/// [`upsert_page_if`], capping any explicit `page.trust_class` against the
/// path's prior live, tombstoned, or deleted version.
pub fn upsert_page_if_non_escalating(
    conn: &mut Connection,
    page: &NewPage,
    precondition: PagePrecondition,
) -> StoreResult<ConditionalUpsert> {
    upsert_page_if_with_lineage_mode(conn, page, precondition, true)
}

fn upsert_page_if_with_lineage_mode(
    conn: &mut Connection,
    page: &NewPage,
    precondition: PagePrecondition,
    cap_to_prior_lineage: bool,
) -> StoreResult<ConditionalUpsert> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let current = latest_page_id_in_tx(&tx, page)?;
    let holds = match precondition {
        PagePrecondition::Absent => current.is_none(),
        PagePrecondition::Latest(expected) => current == Some(expected),
    };
    if !holds {
        return Ok(ConditionalUpsert::Mismatch { current });
    }
    let id = upsert_page_in_tx(&tx, page, now, cap_to_prior_lineage)?;
    tx.commit()?;
    Ok(ConditionalUpsert::Upserted(id))
}

/// Common selection and stamp predicates for a backfill candidate (`s`).
pub(crate) const BACKFILL_SCOPE_AND_JOB_AVAILABLE: &str = "
    NOT EXISTS (
        SELECT 1 FROM purged_scopes t WHERE t.workspace_id = s.workspace_id
          AND (t.project_id = s.project_id OR t.project_id = zeroblob(16))
    )
    AND NOT EXISTS (
        SELECT 1 FROM session_consolidation_jobs j WHERE j.session_id = s.id
          AND j.state IN ('pending', 'running')
    )";

/// Conditionally materialize the page, then stamp its session in one
/// transaction. If the session CAS loses, the page and index changes roll
/// back with it. Without a new page, only the selected live agent page can
/// be attached.
pub(crate) fn backfill_session_summary(
    conn: &mut Connection,
    candidate: &crate::SessionSummaryBackfillCandidate,
    page: Option<&NewPage>,
) -> StoreResult<ConditionalUpsert> {
    let workspace = candidate.workspace_id.as_bytes();
    let project = candidate.project_id.as_bytes();
    let session = candidate.session_id.as_bytes();
    let session_text = candidate.session_id.to_string();
    let path = format!("sessions/{session_text}.md");
    let tx = conn.transaction()?;
    let scope_exists = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE workspace_id = ?1 AND id = ?2)",
        params![workspace, project],
        |row| row.get::<_, bool>(0),
    )?;
    if !scope_exists {
        return Ok(ConditionalUpsert::Mismatch { current: None });
    }
    let current: Option<(Vec<u8>, Option<String>, bool)> = tx
        .query_row(
            "SELECT id, CAST(json_extract(frontmatter_json, '$.session_id') AS TEXT),
                    COALESCE(json_extract(frontmatter_json, '$.consolidated_by') = 'agent', 0)
             FROM pages
             WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND is_latest = 1",
            params![workspace, project, path],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let current_id = current
        .as_ref()
        .map(|(id, _, _)| PageId::from_slice(id))
        .transpose()?;
    let mismatch = ConditionalUpsert::Mismatch {
        current: current_id,
    };
    if !candidate.substantive
        || current_id != candidate.seen_page_id
        || current
            .as_ref()
            .and_then(|(_, owner, _)| owner.as_deref())
            .is_some_and(|owner| owner != session_text)
    {
        return Ok(mismatch);
    }
    let page_id = match page {
        Some(page)
            if page.workspace_id == candidate.workspace_id
                && page.project_id == candidate.project_id
                && page.path.as_str() == path
                && page.frontmatter_json["session_id"].as_str() == Some(session_text.as_str()) =>
        {
            upsert_page_in_tx(&tx, page, Timestamp::now().as_microsecond(), false)?
        }
        None if let Some(id) = current_id
            && current.as_ref().is_some_and(|(_, _, by_agent)| *by_agent) =>
        {
            id
        }
        _ => return Ok(mismatch),
    };

    let sql = format!(
        "UPDATE sessions AS s SET summary_page_id = ?1, ended_observation_count = ?2
         WHERE s.id = ?3 AND s.workspace_id = ?4 AND s.project_id = ?5
           AND s.ended_at = ?6 AND s.summary_page_id IS NULL
           AND (SELECT COUNT(*) FROM observations WHERE session_id = s.id) = ?2
           AND NOT EXISTS (SELECT 1 FROM purged_sessions WHERE session_id = s.id)
           AND {BACKFILL_SCOPE_AND_JOB_AVAILABLE}"
    );
    let changed = tx.execute(
        &sql,
        params![
            page_id.as_bytes(),
            candidate.observation_count,
            session,
            workspace,
            project,
            candidate.ended_at
        ],
    )?;
    if changed == 0 {
        return Ok(mismatch);
    }
    tx.commit()?;
    Ok(ConditionalUpsert::Upserted(page_id))
}

/// Upsert a batch only when every page precondition holds in the batch's
/// transaction. A single mismatch writes nothing.
pub fn upsert_pages_batch_if(
    conn: &mut Connection,
    pages: &[(NewPage, PagePrecondition)],
) -> StoreResult<ConditionalBatchUpsert> {
    upsert_pages_batch_if_with_lineage_mode(conn, pages, false)
}

/// [`upsert_pages_batch_if`], capping each entry's explicit `trust_class`
/// against its path's prior live, tombstoned, or deleted version.
pub fn upsert_pages_batch_if_non_escalating(
    conn: &mut Connection,
    pages: &[(NewPage, PagePrecondition)],
) -> StoreResult<ConditionalBatchUpsert> {
    upsert_pages_batch_if_with_lineage_mode(conn, pages, true)
}

fn upsert_pages_batch_if_with_lineage_mode(
    conn: &mut Connection,
    pages: &[(NewPage, PagePrecondition)],
    cap_to_prior_lineage: bool,
) -> StoreResult<ConditionalBatchUpsert> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    for (index, (page, precondition)) in pages.iter().enumerate() {
        let current = latest_page_id_in_tx(&tx, page)?;
        let holds = match precondition {
            PagePrecondition::Absent => current.is_none(),
            PagePrecondition::Latest(expected) => current == Some(*expected),
        };
        if !holds {
            return Ok(ConditionalBatchUpsert::Mismatch { index, current });
        }
    }
    let mut ids = Vec::with_capacity(pages.len());
    for (page, _) in pages {
        ids.push(upsert_page_in_tx(&tx, page, now, cap_to_prior_lineage)?);
    }
    tx.commit()?;
    Ok(ConditionalBatchUpsert::Upserted(ids))
}

fn latest_page_id_in_tx(tx: &Transaction<'_>, page: &NewPage) -> StoreResult<Option<PageId>> {
    let raw: Option<Vec<u8>> = tx
        .query_row(
            "SELECT id FROM pages \
             WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND is_latest = 1",
            params![
                page.workspace_id.as_bytes(),
                page.project_id.as_bytes(),
                page.path.as_str(),
            ],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|bytes| PageId::from_slice(&bytes).map_err(StoreError::from))
        .transpose()
}

/// Resolve a workspace by name, creating it if missing. Atomic.
pub fn get_or_create_workspace(
    conn: &mut Connection,
    name: &str,
) -> StoreResult<ai_memory_core::WorkspaceId> {
    let tx = conn.transaction()?;
    let existing: Option<Vec<u8>> = tx
        .query_row(
            "SELECT id FROM workspaces WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )
        .optional()?;
    let id = if let Some(bytes) = existing {
        ai_memory_core::WorkspaceId::from_slice(&bytes)?
    } else {
        let id = ai_memory_core::WorkspaceId::new();
        tx.execute(
            "INSERT INTO workspaces (id, name, created_at) VALUES (?1, ?2, ?3)",
            params![id.as_bytes(), name, Timestamp::now().as_microsecond()],
        )?;
        id
    };
    tx.commit()?;
    Ok(id)
}

/// Names of other workspaces that already contain a project called `name`
/// (excluding `workspace_id`), ordered by workspace name. Homonymous
/// projects across workspaces are legal — rows are id-namespaced — but on
/// *creation* a non-empty result is almost always an accidental misroute,
/// so the caller can surface a warning. Runs inside the caller's `tx`.
fn project_name_in_other_workspaces(
    tx: &rusqlite::Transaction<'_>,
    workspace_id: &ai_memory_core::WorkspaceId,
    name: &str,
) -> StoreResult<Vec<String>> {
    let mut stmt = tx.prepare(
        "SELECT w.name FROM projects p \
         JOIN workspaces w ON w.id = p.workspace_id \
         WHERE p.name = ?1 AND p.workspace_id != ?2 \
         ORDER BY w.name",
    )?;
    let rows = stmt
        .query_map(rusqlite::params![name, workspace_id.as_bytes()], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn warn_project_name_in_other_workspaces(name: &str, also_in: &[String]) {
    if !also_in.is_empty() {
        tracing::warn!(
            project = name,
            also_in = ?also_in,
            "creating a project whose name already exists in other workspace(s) — legal (id-namespaced) but often an accidental misroute"
        );
    }
}

/// Resolve a project by `(workspace_id, name)`, creating it if missing.
/// Atomic.
///
/// Test-only: the writer creates through [`get_or_create_project_as`], which
/// applies the server's new-project access mode. This keeps the plain shape
/// the store's own tests build fixtures with; a new project here is `open`.
#[cfg(test)]
pub fn get_or_create_project(
    conn: &mut Connection,
    workspace_id: &ai_memory_core::WorkspaceId,
    name: &str,
    repo_path: Option<&str>,
) -> StoreResult<ai_memory_core::ProjectId> {
    get_or_create_project_as(
        conn,
        workspace_id,
        name,
        repo_path,
        None,
        crate::AccessMode::Open,
    )
    .map(|(id, _)| id)
}

/// The access mode a newly created project starts in.
///
/// `default` is the server's `[auth] new_projects_restricted` setting. The
/// shared reserved projects are always open whatever it says: `scratch` is
/// where every cwd-less event lands, and the global preferences scope and a
/// workspace profile are shared by construction and unioned into everybody's
/// reads. A private profile (`_profile.<user id>`) is always restricted: it
/// exists to be readable by its creator alone.
pub(crate) fn initial_access_mode(name: &str, default: crate::AccessMode) -> crate::AccessMode {
    if name.starts_with(ai_memory_core::profile::USER_PROFILE_PROJECT_PREFIX) {
        crate::AccessMode::Restricted
    } else if name == ai_memory_core::DEFAULT_PROJECT_NAME
        || name == ai_memory_core::GLOBAL_SCOPE_PROJECT
        || name == ai_memory_core::profile::WORKSPACE_PROFILE_PROJECT
    {
        crate::AccessMode::Open
    } else {
        default
    }
}

/// [`get_or_create_project`] on behalf of a user, reporting whether this call
/// created the row.
///
/// When it does, `creator` is recorded in `projects.created_by` (V69) in the
/// same transaction as the insert, and the new project starts in the server's
/// new-project access mode. The choke point admits a project's creator
/// unconditionally, so a creator can always read back what they just made —
/// including a hook capture that opens a new restricted project. A caller that
/// finds the row already there gets no such standing: the choke point then
/// decides against whoever created it, which is what closes the race between
/// two users naming the same new project.
///
/// # Errors
/// Propagates SQLite failures.
pub fn get_or_create_project_as(
    conn: &mut Connection,
    workspace_id: &ai_memory_core::WorkspaceId,
    name: &str,
    repo_path: Option<&str>,
    creator: Option<ai_memory_core::UserId>,
    new_project_mode: crate::AccessMode,
) -> StoreResult<(ai_memory_core::ProjectId, bool)> {
    let repo_path = repo_path.map(normalize_repo_path_key);
    let tx = conn.transaction()?;
    let mut also_in = Vec::new();
    let mut created = false;
    let existing: Option<Vec<u8>> = tx
        .query_row(
            "SELECT id FROM projects WHERE workspace_id = ?1 AND name = ?2",
            params![workspace_id.as_bytes(), name],
            |row| row.get(0),
        )
        .optional()?;
    let id = if let Some(bytes) = existing {
        ai_memory_core::ProjectId::from_slice(&bytes)?
    } else {
        // A name that a promoted project still answers to (its `legacy_name`
        // or `canonical_name`) is not a new project. Inserting a row under it
        // splits one project in two — the capture lands in an empty twin while
        // every read keeps resolving the promoted project — and the name then
        // resolves ambiguously for both paths until someone purges the twin
        // (#1657). Reuse the row the read path already picks, and let the
        // authorization choke point decide whether the caller may write there;
        // an ambiguous name is an error, never another twin. The exact-name
        // lookup above still runs first, so a name that is only a name behaves
        // exactly as before.
        let coordinate = if crate::project_coordinates::supports_coordinates(&tx)? {
            crate::project_coordinates::resolve(&tx, *workspace_id, name)?
        } else {
            None
        };
        match coordinate {
            Some(coordinate) => coordinate.id,
            None => {
                also_in = project_name_in_other_workspaces(&tx, workspace_id, name)?;
                let id = ai_memory_core::ProjectId::new();
                tx.execute(
                    "INSERT INTO projects (id, workspace_id, name, repo_path, created_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        id.as_bytes(),
                        workspace_id.as_bytes(),
                        name,
                        repo_path.as_deref(),
                        Timestamp::now().as_microsecond()
                    ],
                )?;
                // `open` and no creator are the column defaults, so the insert
                // above is the one upstream always ran; only what differs needs
                // a write.
                if initial_access_mode(name, new_project_mode) == crate::AccessMode::Restricted {
                    tx.execute(
                        "UPDATE projects SET access_mode = 'restricted' WHERE id = ?1",
                        params![id.as_bytes()],
                    )?;
                }
                if let Some(creator) = creator {
                    tx.execute(
                        "UPDATE projects SET created_by = ?1 WHERE id = ?2",
                        params![creator.as_bytes(), id.as_bytes()],
                    )?;
                }
                created = true;
                id
            }
        }
    };
    // The scheduler-state row commits in the same transaction as the
    // project row: a crash between a separate commit and this insert used to
    // leave a project with no scheduler state until a later call healed it.
    if scheduler_state_table_exists(&tx)? {
        crate::auto_improve::ensure_scheduler_state(&tx, *workspace_id, id)?;
    }
    tx.commit()?;
    if created {
        warn_project_name_in_other_workspaces(name, &also_in);
    }
    Ok((id, created))
}

/// How [`resolve_project_by_identity`] reached the project it returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityResolution {
    /// A project already carried this identity.
    Matched,
    /// The name-matched project carried no identity and the caller may write
    /// to it, so it took this one. Existing projects migrate this way.
    Claimed,
    /// The name-matched project carried no identity, but the caller may not
    /// write to it. It is returned unclaimed, for the caller's grant check to
    /// refuse — never split, which would let the first outsider after an
    /// upgrade take the identity away from the team whose project it is.
    Unclaimed,
    /// An existing identity-backed project was renamed to its canonical path
    /// name after write authorization, preserving the project UUID.
    Promoted,
    /// No project existed under the name; one was created with the identity.
    Created,
    /// The name belonged to a project with a different identity, so a new one
    /// was created under a distinct name.
    Split,
}

impl IdentityResolution {
    /// Whether this call created the project — and so recorded its creator.
    #[must_use]
    pub fn created(self) -> bool {
        matches!(self, Self::Created | Self::Split)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectNameWriteResolution {
    pub project_id: ai_memory_core::ProjectId,
    pub promoted_from: Option<String>,
    pub authorization_error: Option<ai_memory_core::AuthzError>,
}

/// Result of resolving transient marker aliases for a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectAliasWriteResolution {
    /// Existing project UUID.
    pub project_id: ai_memory_core::ProjectId,
    /// Previous name when canonical promotion committed.
    pub promoted_from: Option<String>,
}

/// Whether a project other than `except` is named `name` in the workspace.
fn name_held_by_another_project(
    tx: &rusqlite::Transaction<'_>,
    workspace_id: &ai_memory_core::WorkspaceId,
    name: &str,
    except: ai_memory_core::ProjectId,
) -> StoreResult<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE workspace_id = ?1 AND name = ?2 AND id <> ?3)",
        params![workspace_id.as_bytes(), name, except.as_bytes()],
        |row| row.get(0),
    )?)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_project_name_for_write(
    conn: &mut Connection,
    workspace_id: &ai_memory_core::WorkspaceId,
    requested: &str,
    principal: Option<&crate::ProjectPrincipal>,
    distinguishes_operators: bool,
    promote: bool,
    new_project_mode: crate::AccessMode,
) -> StoreResult<ProjectNameWriteResolution> {
    let tx = conn.transaction()?;
    let matched = crate::project_coordinates::resolve(&tx, *workspace_id, requested)?;
    if let Some(matched) = matched {
        if let Some(principal) = principal {
            crate::project_authz::resolve_project_authz(
                &tx,
                *workspace_id,
                matched.id,
                principal,
                distinguishes_operators,
            )?
            .authorize(crate::ProjectAccess::Write)
            .map_err(|error| StoreError::Forbidden(error.message()))?;
        }
        let promote_to = promote
            .then(|| crate::project_coordinates::promotion_target(&matched, requested))
            .flatten()
            .map(str::to_owned);
        // A leftover row may still hold the canonical name (#2018); the owner
        // keeps its current name rather than failing the write.
        let promote_to = match promote_to {
            Some(canonical)
                if name_held_by_another_project(&tx, workspace_id, &canonical, matched.id)? =>
            {
                None
            }
            other => other,
        };
        let promoted_from = if let Some(canonical) = promote_to {
            rename_project_in_tx(
                &tx,
                workspace_id,
                &matched.id,
                Some(&matched.current_name),
                &canonical,
                principal.and_then(|principal| principal.user_id),
                "promote_project_name",
            )?;
            Some(matched.current_name)
        } else {
            None
        };
        tx.commit()?;
        return Ok(ProjectNameWriteResolution {
            project_id: matched.id,
            promoted_from,
            authorization_error: None,
        });
    }

    let also_in = project_name_in_other_workspaces(&tx, workspace_id, requested)?;
    let id = insert_project_with_identityless_name(
        &tx,
        workspace_id,
        requested,
        None,
        initial_access_mode(requested, new_project_mode),
        principal.and_then(|principal| principal.user_id),
        Timestamp::now().as_microsecond(),
    )?;
    let authorization_error = match principal {
        Some(principal) => crate::project_authz::resolve_project_authz(
            &tx,
            *workspace_id,
            id,
            principal,
            distinguishes_operators,
        )?
        .authorize(crate::ProjectAccess::Write)
        .err(),
        None => None,
    };
    if scheduler_state_table_exists(&tx)? {
        crate::auto_improve::ensure_scheduler_state(&tx, *workspace_id, id)?;
    }
    tx.commit()?;
    warn_project_name_in_other_workspaces(requested, &also_in);
    Ok(ProjectNameWriteResolution {
        project_id: id,
        promoted_from: None,
        authorization_error,
    })
}

pub(crate) fn resolve_project_aliases_for_write(
    conn: &mut Connection,
    workspace_id: &ai_memory_core::WorkspaceId,
    canonical: &str,
    aliases: &ai_memory_core::repository_identity::MarkerAliases,
    repository: &ai_memory_core::repository_identity::RepositoryIdentity,
    principal: Option<&crate::ProjectPrincipal>,
    distinguishes_operators: bool,
) -> StoreResult<Option<ProjectAliasWriteResolution>> {
    let tx = conn.transaction()?;
    let Some(matched) = crate::project_coordinates::resolve_aliases(
        &tx,
        *workspace_id,
        canonical,
        aliases,
        repository,
    )?
    else {
        return Ok(None);
    };
    if let Some(principal) = principal {
        crate::project_authz::resolve_project_authz(
            &tx,
            *workspace_id,
            matched.id,
            principal,
            distinguishes_operators,
        )?
        .authorize(crate::ProjectAccess::Write)
        .map_err(|error| StoreError::Forbidden(error.message()))?;
    }
    let derived_canonical = ai_memory_core::repository_identity::path_style_name(repository)
        .as_deref()
        == Some(canonical);
    let promote_to = derived_canonical
        .then(|| crate::project_coordinates::promotion_target(&matched, canonical))
        .flatten()
        .map(str::to_owned);
    let promoted_from = if let Some(canonical) = promote_to {
        rename_project_in_tx(
            &tx,
            workspace_id,
            &matched.id,
            Some(&matched.current_name),
            &canonical,
            principal.and_then(|principal| principal.user_id),
            "promote_project_name",
        )?;
        Some(matched.current_name)
    } else {
        None
    };
    tx.commit()?;
    Ok(Some(ProjectAliasWriteResolution {
        project_id: matched.id,
        promoted_from,
    }))
}

fn insert_project_with_identityless_name(
    tx: &rusqlite::Transaction<'_>,
    workspace_id: &ai_memory_core::WorkspaceId,
    name: &str,
    repo_path: Option<&str>,
    mode: crate::AccessMode,
    creator: Option<ai_memory_core::UserId>,
    now: i64,
) -> StoreResult<ai_memory_core::ProjectId> {
    let id = ai_memory_core::ProjectId::new();
    tx.execute(
        "INSERT INTO projects (id, workspace_id, name, repo_path, created_at, access_mode, created_by) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id.as_bytes(),
            workspace_id.as_bytes(),
            name,
            repo_path,
            now,
            mode.as_str(),
            creator.map(|creator| creator.as_bytes().to_vec()),
        ],
    )?;
    Ok(id)
}

/// Resolve the project a repository identity routes to, creating it if
/// needed, in one transaction (#708).
///
/// 1. A project in the workspace already carrying `identity` wins, whatever
///    it is called.
/// 2. Otherwise the candidate is `candidate` (the cwd-prefix parent the hook
///    router found) or the project named `name`:
///    - none → create `name` with the identity;
///    - it carries no identity → claim it when `creator` may write to it (or
///      there is no creator: no database users, or root), else
///      return it unclaimed;
///    - it carries a different identity → create a new project named from
///      the identity ([`ai_memory_core::repository_identity::split_name_base`],
///      then `-2`, `-3`, …).
///
/// Under [`IdentityStyle::Path`](ai_memory_core::repository_identity::IdentityStyle)
/// a project this call creates is named
/// [`path_style_name`](ai_memory_core::repository_identity::path_style_name)
/// instead (#1033), but only while no project in the workspace holds that
/// name or canonical key. A holder with another full identity — typically the
/// same path on another forge — makes the newcomer fall back to the name it
/// would otherwise get and is never merged in. Capture resolution may claim or
/// promote a compatible existing row only after write authorization in this
/// transaction; read-only and non-capture callers never rename.
///
/// An identity already on a project is never overwritten. A created project
/// records its creator in `created_by`, as [`get_or_create_project_as`] does. A
/// split
/// project gets no `repo_path`: the path belongs to the project the name
/// matched, and sharing it would let prefix matching route that project's
/// other captures here.
///
/// # Errors
/// Propagates SQLite failures.
#[allow(clippy::too_many_arguments)]
pub fn resolve_project_by_identity(
    conn: &mut Connection,
    workspace_id: &ai_memory_core::WorkspaceId,
    identity: &ai_memory_core::repository_identity::RepositoryIdentity,
    style: ai_memory_core::repository_identity::IdentityStyle,
    promote: bool,
    name: &str,
    repo_path: Option<&str>,
    candidate: Option<ai_memory_core::ProjectId>,
    creator: Option<ai_memory_core::UserId>,
    new_project_mode: crate::AccessMode,
) -> StoreResult<(ai_memory_core::ProjectId, IdentityResolution)> {
    let repo_path = repo_path.map(normalize_repo_path_key);
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let name_is_free = |tx: &rusqlite::Transaction<'_>, name: &str| -> StoreResult<bool> {
        Ok(tx
            .query_row(
                "SELECT 1 FROM projects WHERE workspace_id = ?1 AND name = ?2",
                params![workspace_id.as_bytes(), name],
                |_| Ok(()),
            )
            .optional()?
            .is_none())
    };
    let canonical_name_available =
        |tx: &rusqlite::Transaction<'_>, name: &str| -> StoreResult<bool> {
            for (column, index) in [
                ("name", "sqlite_autoindex_projects_2"),
                ("canonical_name", "idx_projects_canonical_name"),
            ] {
                let sql = format!(
                    "SELECT 1 FROM projects INDEXED BY {index} \
                     WHERE workspace_id = ?1 AND {column} = ?2 \
                       AND {column} <> '' AND identity <> ?3 LIMIT 1"
                );
                if tx
                    .query_row(
                        &sql,
                        params![workspace_id.as_bytes(), name, identity.identity],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some()
                {
                    return Ok(false);
                }
            }
            Ok(true)
        };
    let path_name = match style {
        ai_memory_core::repository_identity::IdentityStyle::Path => {
            ai_memory_core::repository_identity::path_style_name(identity)
        }
        ai_memory_core::repository_identity::IdentityStyle::HostPath => None,
    };
    let path_name = match path_name {
        Some(path_name) if canonical_name_available(&tx, &path_name)? => Some(path_name),
        _ => None,
    };

    let matched = crate::project_coordinates::matches(&tx, *workspace_id, name, Some(identity))?
        .into_iter()
        .find(|candidate| candidate.provenance.identity);
    let (id, resolution) = if let Some(matched) = matched {
        let promote_to = (promote
            && style == ai_memory_core::repository_identity::IdentityStyle::Path)
            .then(|| crate::project_coordinates::promotion_target(&matched, path_name.as_deref()?))
            .flatten()
            .map(str::to_owned);
        if let Some(canonical) = promote_to {
            let may_write = match creator {
                None => true,
                Some(user) => crate::project_authz::resolve_project_authz(
                    &tx,
                    *workspace_id,
                    matched.id,
                    &crate::ProjectPrincipal::user(user),
                    true,
                )?
                .authorize(crate::ProjectAccess::Write)
                .is_ok(),
            };
            if may_write {
                rename_project_in_tx(
                    &tx,
                    workspace_id,
                    &matched.id,
                    Some(&matched.current_name),
                    &canonical,
                    creator,
                    "promote_project_name",
                )?;
                (matched.id, IdentityResolution::Promoted)
            } else {
                (matched.id, IdentityResolution::Matched)
            }
        } else {
            (matched.id, IdentityResolution::Matched)
        }
    } else {
        let candidate_row: Option<(Vec<u8>, String, String)> = match candidate {
            Some(candidate) => tx
                .query_row(
                    "SELECT id, identity, name FROM projects WHERE workspace_id = ?1 AND id = ?2",
                    params![workspace_id.as_bytes(), candidate.as_bytes()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?,
            None => tx
                .query_row(
                    "SELECT id, identity, name FROM projects WHERE workspace_id = ?1 AND name = ?2",
                    params![workspace_id.as_bytes(), name],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?,
        };
        match candidate_row {
            None => {
                let name = path_name.as_deref().unwrap_or(name);
                let id = insert_project_with_identity(
                    &tx,
                    workspace_id,
                    name,
                    repo_path.as_deref(),
                    identity,
                    initial_access_mode(name, new_project_mode),
                    creator,
                    now,
                )?;
                (id, IdentityResolution::Created)
            }
            Some((bytes, held, current_name)) if held.is_empty() => {
                let id = ai_memory_core::ProjectId::from_slice(&bytes)?;
                // The same decision the choke point makes, on this
                // transaction, so the claim cannot race a grant change.
                let may_write = match creator {
                    None => true,
                    Some(user) => crate::project_authz::resolve_project_authz(
                        &tx,
                        *workspace_id,
                        id,
                        &crate::ProjectPrincipal::user(user),
                        true,
                    )?
                    .authorize(crate::ProjectAccess::Write)
                    .is_ok(),
                };
                if may_write {
                    let canonical_name =
                        ai_memory_core::repository_identity::path_style_name(identity)
                            .unwrap_or_default();
                    let legacy_name =
                        ai_memory_core::repository_identity::legacy_basename_name(identity)
                            .unwrap_or_default();
                    tx.execute(
                        "UPDATE projects SET identity = ?1, identity_source = ?2, \
                         canonical_name = ?3, legacy_name = ?4 WHERE id = ?5",
                        params![
                            identity.identity,
                            identity.source.as_str(),
                            canonical_name,
                            legacy_name,
                            id.as_bytes()
                        ],
                    )?;
                    let promote_to = (promote
                        && style == ai_memory_core::repository_identity::IdentityStyle::Path)
                        .then_some(path_name.as_deref())
                        .flatten()
                        .filter(|canonical| *canonical != current_name);
                    if let Some(canonical) = promote_to {
                        rename_project_in_tx(
                            &tx,
                            workspace_id,
                            &id,
                            Some(&current_name),
                            canonical,
                            creator,
                            "promote_project_name",
                        )?;
                        (id, IdentityResolution::Promoted)
                    } else {
                        (id, IdentityResolution::Claimed)
                    }
                } else {
                    (id, IdentityResolution::Unclaimed)
                }
            }
            Some(_) => {
                let split_name = match path_name {
                    Some(path_name) => path_name,
                    None => {
                        let base = ai_memory_core::repository_identity::split_name_base(
                            &identity.identity,
                        );
                        let mut split_name = base.clone();
                        let mut n = 2_u32;
                        while !name_is_free(&tx, &split_name)? {
                            split_name = format!("{base}-{n}");
                            n += 1;
                        }
                        split_name
                    }
                };
                let id = insert_project_with_identity(
                    &tx,
                    workspace_id,
                    &split_name,
                    None,
                    identity,
                    initial_access_mode(&split_name, new_project_mode),
                    creator,
                    now,
                )?;
                (id, IdentityResolution::Split)
            }
        }
    };
    if resolution.created() && scheduler_state_table_exists(&tx)? {
        crate::auto_improve::ensure_scheduler_state(&tx, *workspace_id, id)?;
    }
    tx.commit()?;
    Ok((id, resolution))
}

#[allow(clippy::too_many_arguments)]
fn insert_project_with_identity(
    tx: &rusqlite::Transaction<'_>,
    workspace_id: &ai_memory_core::WorkspaceId,
    name: &str,
    repo_path: Option<&str>,
    identity: &ai_memory_core::repository_identity::RepositoryIdentity,
    mode: crate::AccessMode,
    creator: Option<ai_memory_core::UserId>,
    now: i64,
) -> StoreResult<ai_memory_core::ProjectId> {
    let id = ai_memory_core::ProjectId::new();
    let canonical_name =
        ai_memory_core::repository_identity::path_style_name(identity).unwrap_or_default();
    let legacy_name =
        ai_memory_core::repository_identity::legacy_basename_name(identity).unwrap_or_default();
    tx.execute(
        "INSERT INTO projects \
         (id, workspace_id, name, repo_path, created_at, identity, identity_source, access_mode, \
          created_by, canonical_name, legacy_name) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            id.as_bytes(),
            workspace_id.as_bytes(),
            name,
            repo_path,
            now,
            identity.identity,
            identity.source.as_str(),
            mode.as_str(),
            creator.map(|creator| creator.as_bytes().to_vec()),
            canonical_name,
            legacy_name,
        ],
    )?;
    Ok(id)
}

/// Delete "hollow" project rows: zero pages (any version), zero sessions,
/// zero observations, zero handoffs, zero managed workstreams, zero sent or
/// received agent messages (including claimed/cancelled history), zero
/// retrieval history, zero auto-improve runs/proposals/rejections, zero
/// purge tombstones, and older than `min_age_days`.
/// (The per-project scheduler-state row is bookkeeping created for every
/// project and does not count as data.) These are pure bookkeeping noise left
/// behind by probes, renames, and failed first events — nothing exists to lose,
/// which is what makes this safe to run on a schedule (the operator-driven
/// `purge-project` covers everything that actually holds data). Reserved
/// projects (`scratch`, the cwd-less fallback; `_global`, the preferences
/// scope; `_profile` and `_profile.<user id>`, the profile scopes) are exempt
/// even when empty. Returns the deleted names for logging.
///
/// # Errors
/// Propagates SQLite failures.
pub fn sweep_hollow_projects(conn: &mut Connection, min_age_days: u32) -> StoreResult<Vec<String>> {
    let cutoff =
        Timestamp::now().as_microsecond() - i64::from(min_age_days) * 24 * 60 * 60 * 1_000_000;
    let tx = conn.transaction()?;
    // Message endpoints and retrieval-history project IDs are NOT NULL.
    // Build their project-id set once per statement to include retained
    // history without scanning it for each project.
    let names: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT name FROM projects
             WHERE name NOT IN ('scratch', ?1, '_profile')
               AND name NOT LIKE '\\_profile.%' ESCAPE '\\'
               AND created_at < ?2
               AND NOT EXISTS (SELECT 1 FROM pages        WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM sessions     WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM observations WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM handoffs     WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM workstreams  WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM purged_sessions WHERE project_id = projects.id)
               AND id NOT IN (
                   SELECT from_project_id FROM agent_messages
                   UNION SELECT to_project_id FROM agent_messages
                   UNION SELECT project_id FROM retrieval_history
               )
               AND NOT EXISTS (SELECT 1 FROM auto_improve_runs      WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM auto_improve_proposals WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM auto_improve_rejections WHERE project_id = projects.id)",
        )?;
        let rows = stmt.query_map(
            params![ai_memory_core::GLOBAL_SCOPE_PROJECT, cutoff],
            |row| row.get::<_, String>(0),
        )?;
        rows.collect::<Result<_, _>>()?
    };
    if !names.is_empty() {
        tx.execute(
            "DELETE FROM projects
             WHERE name NOT IN ('scratch', ?1, '_profile')
               AND name NOT LIKE '\\_profile.%' ESCAPE '\\'
               AND created_at < ?2
               AND NOT EXISTS (SELECT 1 FROM pages        WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM sessions     WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM observations WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM handoffs     WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM workstreams  WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM purged_sessions WHERE project_id = projects.id)
               AND id NOT IN (
                   SELECT from_project_id FROM agent_messages
                   UNION SELECT to_project_id FROM agent_messages
                   UNION SELECT project_id FROM retrieval_history
               )
               AND NOT EXISTS (SELECT 1 FROM auto_improve_runs      WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM auto_improve_proposals WHERE project_id = projects.id)
               AND NOT EXISTS (SELECT 1 FROM auto_improve_rejections WHERE project_id = projects.id)",
            params![ai_memory_core::GLOBAL_SCOPE_PROJECT, cutoff],
        )?;
    }
    tx.commit()?;
    Ok(names)
}

/// NULL out `repo_path` values that act as longest-prefix-match catch-alls
/// (issue #103), so every project nested beneath them stops resolving to the
/// wrong row after upgrade. A one-shot startup heal; idempotent (a healed row
/// is NULL and drops out of the candidate set, so a second pass heals 0).
/// Returns the number of rows healed.
///
/// A row is healed when:
/// - `repo_path` is one of the two broad sentinels -- filesystem root (`/`)
///   or the operator's home directory (`home`, when provided). These are
///   healed even if they happen to be git work-tree roots (e.g. a dotfiles
///   repo checked out at `$HOME`): as prefix keys they swallow everything
///   beneath them.
/// - otherwise, `repo_path` EXISTS on this host but is NOT a git work-tree
///   root (e.g. a bare `~/projects` cwd the original corruption captured).
///
/// A `repo_path` that does NOT exist on this host is left untouched: under a
/// remote/multi-user daemon it may be a client path for another user, or a
/// temporarily unmounted drive, and destroying it would wipe a valid prefix
/// key. This safety rule is mandatory.
pub fn heal_catch_all_repo_paths(conn: &mut Connection, home: Option<&str>) -> StoreResult<u64> {
    let home = home.map(normalize_repo_path_key);
    let candidates: Vec<(Vec<u8>, String)> = {
        let mut stmt =
            conn.prepare("SELECT id, repo_path FROM projects WHERE repo_path IS NOT NULL")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let to_null: Vec<Vec<u8>> = candidates
        .into_iter()
        .filter(|(_, repo_path)| should_heal_repo_path(repo_path, home.as_deref()))
        .map(|(id, _)| id)
        .collect();
    let tx = conn.transaction()?;
    for id in &to_null {
        tx.execute(
            "UPDATE projects SET repo_path = NULL WHERE id = ?1",
            params![id],
        )?;
    }
    tx.commit()?;
    Ok(u64::try_from(to_null.len()).unwrap_or(0))
}

/// Decide whether a non-NULL `repo_path` is a prefix-match catch-all that
/// should be NULLed. See [`heal_catch_all_repo_paths`] for the full rule.
fn should_heal_repo_path(repo_path: &str, home: Option<&str>) -> bool {
    let repo_path_key = normalize_repo_path_key(repo_path);
    if repo_path_key == "/" || home == Some(repo_path_key.as_str()) {
        return true; // broad sentinels, healed even if they look like git roots
    }
    let p = std::path::Path::new(repo_path);
    // Non-existent paths (and stat errors) are left alone: multi-user/unmounted
    // safety. An existing path is a catch-all only when its `.git` is
    // definitively absent (a normal repo has a `.git` dir, a worktree/submodule
    // a `.git` file); a `.git` stat error preserves the row, same as the
    // path-existence check above.
    matches!(p.try_exists(), Ok(true)) && matches!(p.join(".git").try_exists(), Ok(false))
}

fn normalize_repo_path_key(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    if normalized.len() > 1 {
        normalized.trim_end_matches('/').to_string()
    } else {
        normalized
    }
}

fn scheduler_state_table_exists(conn: &Connection) -> StoreResult<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'auto_improve_scheduler_state'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Insert a workspace with an **explicit id**, idempotent. Unlike
/// [`get_or_create_workspace`] (which mints a fresh id), this preserves the id
/// the caller already holds — used by `reindex`, which recovers the id from the
/// wiki directory name so the rebuilt index keys pages by the same
/// `(workspace_id, project_id)` the on-disk tree is laid out under. Re-running
/// is a no-op (`ON CONFLICT(id)`). `created_at` is the rebuild time.
pub fn ensure_workspace_with_id(
    conn: &mut Connection,
    id: ai_memory_core::WorkspaceId,
    name: &str,
) -> StoreResult<()> {
    conn.execute(
        "INSERT INTO workspaces (id, name, created_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(id) DO NOTHING",
        params![id.as_bytes(), name, Timestamp::now().as_microsecond()],
    )?;
    let existing: Option<String> = conn
        .query_row(
            "SELECT name FROM workspaces WHERE id = ?1",
            params![id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    match existing {
        Some(existing) if existing == name => Ok(()),
        Some(existing) => Err(StoreError::Duplicate(format!(
            "workspace id {id} already exists as name '{existing}', not manifest name '{name}'"
        ))),
        None => Err(StoreError::NotFound(format!(
            "workspace id {id} was not inserted"
        ))),
    }?;
    Ok(())
}

/// Insert a project with an **explicit id** under `workspace_id`, idempotent.
/// The reindex counterpart of [`ensure_workspace_with_id`].
pub fn ensure_project_with_id(
    conn: &mut Connection,
    id: ai_memory_core::ProjectId,
    workspace_id: ai_memory_core::WorkspaceId,
    name: &str,
    repo_path: Option<&str>,
    identity: Option<&ai_memory_core::repository_identity::RepositoryIdentity>,
) -> StoreResult<()> {
    let repo_path = repo_path.map(normalize_repo_path_key);
    let identity_value = identity.map(|value| value.identity.as_str()).unwrap_or("");
    let identity_source = identity.map(|value| value.source.as_str()).unwrap_or("");
    let canonical_name = identity
        .and_then(ai_memory_core::repository_identity::path_style_name)
        .unwrap_or_default();
    let legacy_name = identity
        .and_then(ai_memory_core::repository_identity::legacy_basename_name)
        .unwrap_or_default();
    let tx = conn.transaction()?;
    let inserted = tx.execute(
        "INSERT INTO projects (id, workspace_id, name, repo_path, created_at, \
         identity, identity_source, canonical_name, legacy_name) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) ON CONFLICT(id) DO NOTHING",
        params![
            id.as_bytes(),
            workspace_id.as_bytes(),
            name,
            repo_path.as_deref(),
            Timestamp::now().as_microsecond(),
            identity_value,
            identity_source,
            canonical_name,
            legacy_name
        ],
    )?;
    let also_in = if inserted > 0 {
        project_name_in_other_workspaces(&tx, &workspace_id, name)?
    } else {
        Vec::new()
    };
    type ProjectRow = (
        Vec<u8>,
        String,
        Option<String>,
        String,
        String,
        String,
        String,
    );
    let existing: Option<ProjectRow> = tx
        .query_row(
            "SELECT workspace_id, name, repo_path, identity, identity_source, \
             canonical_name, legacy_name FROM projects WHERE id = ?1",
            params![id.as_bytes()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?;
    match existing {
        Some((
            existing_ws,
            existing_name,
            existing_repo_path,
            existing_identity,
            existing_source,
            existing_canonical,
            existing_legacy,
        )) if existing_ws.as_slice() == workspace_id.as_bytes()
            && existing_name == name
            && existing_repo_path.as_deref() == repo_path.as_deref()
            && existing_identity == identity_value
            && existing_source == identity_source
            && existing_canonical == canonical_name
            && existing_legacy == legacy_name =>
        {
            Ok(())
        }
        Some((
            existing_ws,
            existing_name,
            existing_repo_path,
            existing_identity,
            existing_source,
            existing_canonical,
            existing_legacy,
        )) => Err(StoreError::Duplicate(format!(
            "project id {id} already exists with workspace_id bytes length {}, name='{existing_name}', repo_path={existing_repo_path:?}, identity={existing_identity:?}, identity_source={existing_source:?}, canonical_name={existing_canonical:?}, legacy_name={existing_legacy:?}; manifest has workspace={workspace_id}, name='{name}', repo_path={repo_path:?}, identity={identity_value:?}, identity_source={identity_source:?}, canonical_name={canonical_name:?}, legacy_name={legacy_name:?}",
            existing_ws.len(),
        ))),
        None => Err(StoreError::NotFound(format!(
            "project id {id} was not inserted"
        ))),
    }?;
    tx.commit()?;
    if inserted > 0 {
        warn_project_name_in_other_workspaces(name, &also_in);
    }
    Ok(())
}

/// Assert that `project_id` currently belongs to `workspace_id`.
///
/// Wiki writes call this before touching the filesystem so a stale hook/cache
/// carrying the old workspace for a moved project fails before it can create an
/// orphan file. The pairing INSERT triggers are still the final SQL backstop.
///
/// The two ways this fails need different words, because they send a reader
/// looking in different places. A project that moved workspaces is a stale
/// pairing: the row exists, and the caller's copy of its scope is out of date.
/// A project id with no row at all is a dangling reference — nothing moved,
/// and there is no scoping question to answer. Reporting the second as "does
/// not belong to workspace X" costs whoever reads that line a hunt for a
/// workspace/project mismatch that does not exist. The disambiguating query
/// runs only on the failure path, so the common case still pays one lookup.
pub fn ensure_project_workspace(
    conn: &Connection,
    workspace_id: &WorkspaceId,
    project_id: &ProjectId,
) -> StoreResult<()> {
    let found = conn
        .query_row(
            "SELECT 1 FROM projects WHERE id = ?1 AND workspace_id = ?2",
            params![project_id.as_bytes(), workspace_id.as_bytes()],
            |_| Ok(()),
        )
        .optional()?;
    if found.is_some() {
        return Ok(());
    }
    let owner: Option<Vec<u8>> = conn
        .query_row(
            "SELECT workspace_id FROM projects WHERE id = ?1",
            params![project_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    Err(StoreError::NotFound(match owner {
        Some(owner) => format!(
            "project {project_id} does not belong to workspace {workspace_id}; \
             it belongs to {}",
            WorkspaceId::from_slice(&owner)?
        ),
        None => format!("project {project_id} does not exist"),
    }))
}

/// Upsert a batch of pages inside one transaction. Either *all* pages
/// land (each becoming the new `is_latest=true` version) or none do.
///
/// This is the M7b atomic-fan-out path: the consolidator can hand a
/// list of {sessions, concepts, decisions} pages and trust that
/// either the whole batch supersedes or the wiki is unchanged.
pub fn upsert_pages_batch(conn: &mut Connection, pages: &[NewPage]) -> StoreResult<Vec<PageId>> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let mut out = Vec::with_capacity(pages.len());
    for page in pages {
        let id = upsert_page_in_tx(&tx, page, now, false)?;
        out.push(id);
    }
    tx.commit()?;
    Ok(out)
}

struct ExistingPageVersion {
    id: Vec<u8>,
    body_sha256: Vec<u8>,
    frontmatter_json: String,
    title: String,
    tier: String,
    pinned: i64,
    trust_class: TrustClass,
}

/// Convert the SQL rank (`0 = tool_result`, `1 = model_generated`,
/// `2 = operator_authored`) back to [`TrustClass`].
pub(crate) const fn trust_class_from_rank(rank: i64) -> TrustClass {
    match rank {
        0 => TrustClass::ToolResult,
        1 => TrustClass::ModelGenerated,
        _ => TrustClass::OperatorAuthored,
    }
}

/// Parse a stored `trust_class` column string, defaulting to
/// [`TrustClass::ModelGenerated`] only if unrecognized (CHECK constraint
/// prevents unknown values in migrated databases).
pub(crate) fn parse_trust_class_str(raw: &str) -> TrustClass {
    raw.parse::<TrustClass>()
        .unwrap_or(TrustClass::ModelGenerated)
}

#[cfg(test)]
pub(crate) fn has_trust_class_column(conn: &Connection, table: &str) -> bool {
    let sql = match table {
        "pages" => "SELECT 1 FROM pragma_table_info('pages') WHERE name = 'trust_class' LIMIT 1",
        "observations" => {
            "SELECT 1 FROM pragma_table_info('observations') WHERE name = 'trust_class' LIMIT 1"
        }
        _ => return false,
    };
    conn.query_row(sql, [], |row| row.get::<_, i64>(0))
        .optional()
        .ok()
        .flatten()
        .is_some()
}

#[cfg(not(test))]
pub(crate) const fn has_trust_class_column(_conn: &Connection, _table: &str) -> bool {
    true
}

/// Normalise a page path into FTS-friendly search text, indexing BOTH forms
/// so either a whole-slug or a single-word query hits:
/// - segments: `/` and `.` → space, KEEPING `-`/`_` (FTS token chars) so the
///   full hyphenated slug stays one token (`foo-bar` matches a `"foo-bar"`
///   query);
/// - words: also split `-`/`_` so each word is its own token (`bar` matches).
///
/// `notes/foo-bar.md` → `notes foo-bar md notes foo bar md`.
///
/// MUST stay byte-identical to the backfill expression in migration V17 so
/// the `rebuild` and live-write paths index the same text (matching bm25
/// term frequencies, not just the same match set).
pub(crate) fn path_search_text(path: &str) -> String {
    let segments = path.replace(['/', '.'], " ");
    let words = segments.replace(['-', '_'], " ");
    format!("{segments} {words}")
}

/// Count latest page rows whose frontmatter is not yet OKF-conformant
/// (missing `type` or `generated.at`). Read-only; the migration uses it
/// to decide whether the backup gate must engage at all.
pub fn okf_nonconformant_latest_pages(conn: &Connection) -> StoreResult<u64> {
    let mut stmt = conn.prepare("SELECT path, frontmatter_json FROM pages WHERE is_latest = 1")?;
    let rows: Vec<(String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut pending = 0u64;
    for (path, fm_str) in rows {
        let fm: serde_json::Value = serde_json::from_str(&fm_str).unwrap_or_default();
        let mut conformed = fm.clone();
        ai_memory_core::okf::conform_frontmatter(&path, &mut conformed);
        if conformed != fm || ai_memory_core::okf::generated_at(&fm).is_none() {
            pending += 1;
        }
    }
    Ok(pending)
}

/// One latest-page row rewritten in place by [`okf_migrate_latest_pages`].
#[derive(Debug, Clone)]
pub struct OkfMigratedPage {
    /// Owning workspace.
    pub workspace_id: ai_memory_core::WorkspaceId,
    /// Owning project.
    pub project_id: ai_memory_core::ProjectId,
    /// Wiki-relative page path.
    pub path: String,
    /// The `generated.at` stamped from the row's own `updated_at`.
    pub generated_at: String,
}

/// One-shot OKF migration of every latest page row (docs/okf.md): conform
/// the frontmatter IN PLACE — same id, same version row, `updated_at`
/// untouched, body untouched — stamping `generated.at` from the row's own
/// `updated_at` so nothing looks freshly written. Historical versions
/// (`is_latest = 0`) stay as they were. Idempotent: conformed rows are
/// left alone, so a re-run rewrites zero pages.
pub fn okf_migrate_latest_pages(conn: &mut Connection) -> StoreResult<Vec<OkfMigratedPage>> {
    type LatestPageRow = (Vec<u8>, Vec<u8>, Vec<u8>, String, String, i64);
    let tx = conn.transaction()?;
    let mut migrated = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, workspace_id, project_id, path, frontmatter_json, updated_at              FROM pages WHERE is_latest = 1",
        )?;
        let rows: Vec<LatestPageRow> = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        drop(stmt);
        for (id, ws, proj, path, fm_str, updated_at) in rows {
            let fm: serde_json::Value = serde_json::from_str(&fm_str).unwrap_or_default();
            let mut conformed = fm.clone();
            ai_memory_core::okf::conform_frontmatter(&path, &mut conformed);
            let at = jiff::Timestamp::from_microsecond(updated_at)
                .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
                .strftime("%Y-%m-%dT%H:%M:%SZ")
                .to_string();
            if ai_memory_core::okf::generated_at(&conformed).is_none() {
                ai_memory_core::okf::stamp_generated_at(&mut conformed, &at);
            }
            if conformed == fm {
                continue;
            }
            tx.execute(
                "UPDATE pages SET frontmatter_json = ?1 WHERE id = ?2",
                params![serde_json::to_string(&conformed)?, id],
            )?;
            migrated.push(OkfMigratedPage {
                workspace_id: ai_memory_core::WorkspaceId::from_slice(&ws)?,
                project_id: ai_memory_core::ProjectId::from_slice(&proj)?,
                path,
                generated_at: ai_memory_core::okf::generated_at(&conformed)
                    .unwrap_or(&at)
                    .to_string(),
            });
        }
    }
    tx.commit()?;
    Ok(migrated)
}

/// A latest page whose `expires_at` is a bare `YYYY-MM-DD`, returned by
/// [`repair_date_only_stale_after`] so the wiki layer can check its file.
#[derive(Debug, Clone)]
pub struct DateOnlyTtlPage {
    /// Owning workspace.
    pub workspace_id: ai_memory_core::WorkspaceId,
    /// Owning project.
    pub project_id: ai_memory_core::ProjectId,
    /// Wiki-relative page path.
    pub path: String,
}

/// What a [`repair_date_only_stale_after`] pass did.
#[derive(Debug, Default, Clone)]
pub struct StaleAfterRepair {
    /// Latest rows whose `stale_after` was rewritten in place.
    pub rows_repaired: u64,
    /// Every latest page with a date-only `expires_at`, repaired or not.
    pub date_only_pages: Vec<DateOnlyTtlPage>,
}

/// Idempotent startup repair of the OKF `stale_after` that builds before
/// [`ai_memory_core::okf::repair_date_only_stale_after`] copied verbatim
/// from a date-only `expires_at`. Same in-place rules as
/// [`okf_migrate_latest_pages`]: same id, same version row, `updated_at`
/// and `generated.at` untouched, historical versions left as they were.
/// A repaired store rewrites nothing on the next run.
///
/// Every date-only page is returned, not only the rows rewritten here, so
/// the wiki's file pass still finds a file whose row an earlier, interrupted
/// run already repaired. The set is small: pages with a date-only TTL.
pub fn repair_date_only_stale_after(conn: &mut Connection) -> StoreResult<StaleAfterRepair> {
    type LatestPageRow = (Vec<u8>, Vec<u8>, Vec<u8>, String, String);
    let tx = conn.transaction()?;
    let mut repair = StaleAfterRepair::default();
    {
        // The LIKE only narrows the scan; the TTL is checked on the parsed
        // frontmatter below.
        let mut stmt = tx.prepare(
            "SELECT id, workspace_id, project_id, path, frontmatter_json FROM pages \
             WHERE is_latest = 1 AND frontmatter_json LIKE '%\"expires_at\"%'",
        )?;
        let rows: Vec<LatestPageRow> = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        drop(stmt);
        for (id, ws, proj, path, fm_str) in rows {
            let Ok(mut fm) = serde_json::from_str::<serde_json::Value>(&fm_str) else {
                continue;
            };
            let date_only = fm
                .get("expires_at")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|raw| {
                    raw.trim().parse::<jiff::Timestamp>().is_err()
                        && ai_memory_core::parse_expires_at_instant(raw).is_some()
                });
            if !date_only {
                continue;
            }
            if ai_memory_core::okf::repair_date_only_stale_after(&mut fm) {
                tx.execute(
                    "UPDATE pages SET frontmatter_json = ?1 WHERE id = ?2",
                    params![serde_json::to_string(&fm)?, id],
                )?;
                repair.rows_repaired += 1;
            }
            repair.date_only_pages.push(DateOnlyTtlPage {
                workspace_id: ai_memory_core::WorkspaceId::from_slice(&ws)?,
                project_id: ai_memory_core::ProjectId::from_slice(&proj)?,
                path,
            });
        }
    }
    tx.commit()?;
    Ok(repair)
}

/// Stamp the per-version `generated.at` (write time, UTC) onto conformed
/// frontmatter and serialize it. Runs only on the paths that create a new
/// version row — the idempotent short-circuit above never reaches it, so
/// an unchanged page keeps its original timestamp.
fn stamped_frontmatter(mut conformed: serde_json::Value, now_us: i64) -> StoreResult<String> {
    // The wiki layer stamps (or inherits) `generated.at` before the file
    // is emitted; keep that value so file and row stay byte-aligned. The
    // stamp here covers writers that reach the store without a wiki file.
    if ai_memory_core::okf::generated_at(&conformed).is_none() {
        let ts = jiff::Timestamp::from_microsecond(now_us)
            .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
            .strftime("%Y-%m-%dT%H:%M:%SZ")
            .to_string();
        ai_memory_core::okf::stamp_generated_at(&mut conformed, &ts);
    }
    Ok(serde_json::to_string(&conformed)?)
}

/// Rows the CJK backfill indexes per transaction before it truncates the WAL.
const CJK_BACKFILL_BATCH: i64 = 256;

/// Rows added by [`backfill_cjk_indexes`] while opening an upgraded store.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CjkBackfillSummary {
    pub(crate) pages: u64,
    pub(crate) observations: u64,
}

/// Repair missing rows in the derived CJK indexes before readers start.
///
/// Every source row receives an auxiliary row, including Latin-only content
/// (whose terms are empty). That makes this an idempotent anti-join instead of
/// rescanning every Latin row at each startup. Deletes and direct content
/// updates remove the derived row through V87 triggers, so a crash or an
/// offline maintenance edit converges here on the next open.
pub(crate) fn backfill_cjk_indexes(conn: &mut Connection) -> StoreResult<CjkBackfillSummary> {
    backfill_cjk_indexes_in_batches(conn, CJK_BACKFILL_BATCH)
}

/// [`backfill_cjk_indexes`] with an explicit batch size (tests use a tiny
/// batch to drive the cursor across several batches).
///
/// Each batch resumes after the highest rowid the previous one indexed. A
/// batch returns the missing rows in rowid order and indexes every one of
/// them before it commits, so no row below the cursor is still missing and
/// the anti-join probes each source row once. The cursor is an inclusive
/// lower bound, so the first batch also covers a row at `i64::MIN`. Without
/// the cursor every batch filtered from the first rowid again and re-probed
/// the whole indexed prefix, so the pass slowed down as it went: quadratic in
/// the row count, hours of startup on a store with 1.6 million observations
/// (#1652).
fn has_backfill_watermarks_table(conn: &Connection) -> StoreResult<bool> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'backfill_watermarks')",
        [],
        |row| row.get(0),
    )?;
    Ok(exists)
}

fn load_backfill_watermark(conn: &Connection, name: &str) -> StoreResult<Option<i64>> {
    if !has_backfill_watermarks_table(conn)? {
        return Ok(None);
    }
    conn.query_row(
        "SELECT max_rowid FROM backfill_watermarks WHERE name = ?1",
        params![name],
        |row| row.get(0),
    )
    .optional()
    .map_err(StoreError::from)
}

fn save_backfill_watermark_if_advanced(
    conn: &Connection,
    table: &str,
    name: &str,
    prev: Option<i64>,
) -> StoreResult<()> {
    if !has_backfill_watermarks_table(conn)? {
        return Ok(());
    }
    let max_rowid: Option<i64> =
        conn.query_row(&format!("SELECT MAX(rowid) FROM {table}"), [], |row| {
            row.get(0)
        })?;
    if let Some(max_r) = max_rowid
        && prev.is_none_or(|p| max_r > p)
    {
        conn.execute(
            "INSERT INTO backfill_watermarks (name, max_rowid) VALUES (?1, ?2) \
             ON CONFLICT (name) DO UPDATE SET max_rowid = excluded.max_rowid",
            params![name, max_r],
        )?;
    }
    Ok(())
}

pub(crate) fn backfill_cjk_indexes_in_batches(
    conn: &mut Connection,
    batch: i64,
) -> StoreResult<CjkBackfillSummary> {
    type PageRow = (i64, String, String, String);
    type ObservationRow = (i64, String, String);
    let batch = batch.max(1);
    let mut summary = CjkBackfillSummary::default();

    let pages_watermark = load_backfill_watermark(conn, "cjk_pages")?;
    let mut from = match pages_watermark {
        Some(w) if w == i64::MAX => i64::MAX,
        Some(w) => w + 1,
        None => i64::MIN,
    };
    let mut pages_done = pages_watermark == Some(i64::MAX);
    while !pages_done {
        let tx = conn.transaction()?;
        let rows: Vec<PageRow> = {
            let mut stmt = tx.prepare(
                "SELECT p.rowid, p.title, p.body, p.path_search FROM pages p \
                 WHERE p.rowid >= ?1 \
                 AND NOT EXISTS (SELECT 1 FROM pages_cjk_fts f WHERE f.rowid = p.rowid) \
                 ORDER BY p.rowid LIMIT ?2",
            )?;
            stmt.query_map(params![from, batch], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<_, _>>()?
        };
        if rows.is_empty() {
            tx.commit()?;
            pages_done = true;
            continue;
        }
        for (rowid, title, body, path_search) in &rows {
            index_page_cjk(&tx, *rowid, title, body, path_search)?;
            if *rowid == i64::MAX {
                pages_done = true;
            } else {
                from = rowid + 1;
            }
        }
        summary.pages += rows.len() as u64;
        tx.commit()?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    save_backfill_watermark_if_advanced(conn, "pages", "cjk_pages", pages_watermark)?;

    let obs_watermark = load_backfill_watermark(conn, "cjk_observations")?;
    from = match obs_watermark {
        Some(w) if w == i64::MAX => i64::MAX,
        Some(w) => w + 1,
        None => i64::MIN,
    };
    let mut obs_done = obs_watermark == Some(i64::MAX);
    while !obs_done {
        let tx = conn.transaction()?;
        let rows: Vec<ObservationRow> = {
            let mut stmt = tx.prepare(
                "SELECT o.rowid, o.title, o.body FROM observations o \
                 WHERE o.rowid >= ?1 AND NOT EXISTS ( \
                     SELECT 1 FROM observations_cjk_fts f WHERE f.rowid = o.rowid \
                 ) ORDER BY o.rowid LIMIT ?2",
            )?;
            stmt.query_map(params![from, batch], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<_, _>>()?
        };
        if rows.is_empty() {
            tx.commit()?;
            obs_done = true;
            continue;
        }
        for (rowid, title, body) in &rows {
            index_observation_cjk(&tx, *rowid, title, body)?;
            if *rowid == i64::MAX {
                obs_done = true;
            } else {
                from = rowid + 1;
            }
        }
        summary.observations += rows.len() as u64;
        tx.commit()?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    save_backfill_watermark_if_advanced(conn, "observations", "cjk_observations", obs_watermark)?;
    Ok(summary)
}

fn index_page_cjk(
    conn: &Connection,
    rowid: i64,
    title: &str,
    body: &str,
    path_search: &str,
) -> StoreResult<()> {
    let result = conn.execute(
        "INSERT INTO pages_cjk_fts(rowid, title, body, path_search) VALUES (?1, ?2, ?3, ?4)",
        params![
            rowid,
            cjk_index_terms(title),
            cjk_index_terms(body),
            cjk_index_terms(path_search)
        ],
    );
    finish_cjk_index_write(result)
}

fn index_observation_cjk(
    conn: &Connection,
    rowid: i64,
    title: &str,
    body: &str,
) -> StoreResult<()> {
    let result = conn.execute(
        "INSERT INTO observations_cjk_fts(rowid, title, body) VALUES (?1, ?2, ?3)",
        params![rowid, cjk_index_terms(title), cjk_index_terms(body)],
    );
    finish_cjk_index_write(result)
}

fn finish_cjk_index_write(result: rusqlite::Result<usize>) -> StoreResult<()> {
    match result {
        Ok(_) => Ok(()),
        Err(error) => {
            // Historical migration tests deliberately stop at V18/V19/V33
            // and then exercise current operation helpers against that frozen
            // schema. A real Store migrates through V87 before the writer is
            // spawned, so a missing table remains a fatal integrity error in
            // every production build.
            #[cfg(test)]
            if error.to_string().contains("no such table:")
                && error.to_string().contains("_cjk_fts")
            {
                return Ok(());
            }
            Err(error.into())
        }
    }
}

/// What a [`backfill_entity_index`] pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EntityBackfillSummary {
    /// Latest pages that gained at least one entity link.
    pub pages_backfilled: u64,
    /// Entity→page links inserted.
    pub links_added: u64,
}

/// One-shot, idempotent backfill of the entity index from existing
/// frontmatter (docs/temporal.md).
///
/// The entity retrieval stream and every `as_of` timeline read from
/// `entities` / `entity_page_links`, which are populated only when a page
/// is written with entities. Historically those came from an LLM
/// consolidator's `entities:` field, absent on the bulk of a real store —
/// bootstrapped pages predate it and stable pages are never
/// re-consolidated — so both features sat empty on mature deployments.
///
/// This derives each latest page's entities from its `tags`/`entities`
/// frontmatter (the exact rule the write path now uses,
/// [`ai_memory_core::frontmatter_entity_names`]) and attaches the links
/// the page version never got, with `valid_from` = the version's
/// `created_at` — the same window semantics the V56 migration used, and
/// honest because those tags have lived in the frontmatter since that
/// version was written.
///
/// Only latest pages that currently have NO entity links are considered,
/// so a store whose pages were written through the fixed path is a cheap
/// no-op and a re-run inserts nothing (the link insert is also
/// `ON CONFLICT DO NOTHING`). Superseded versions are left untouched.
pub fn backfill_entity_index(conn: &mut Connection) -> StoreResult<EntityBackfillSummary> {
    type CandidateRow = (Vec<u8>, Vec<u8>, Vec<u8>, String, i64);
    let watermark = load_backfill_watermark(conn, "entity_pages")?;
    let from = match watermark {
        Some(w) if w == i64::MAX => return Ok(EntityBackfillSummary::default()),
        Some(w) => w + 1,
        None => i64::MIN,
    };
    let tx = conn.transaction()?;
    let mut summary = EntityBackfillSummary::default();
    {
        let rows: Vec<CandidateRow> = {
            let mut stmt = tx.prepare(
                "SELECT p.id, p.workspace_id, p.project_id, p.frontmatter_json, p.created_at \
                 FROM pages p \
                 WHERE p.rowid >= ?1 \
                   AND p.is_latest = 1 \
                   AND NOT EXISTS ( \
                       SELECT 1 FROM entity_page_links l WHERE l.page_id = p.id \
                   )",
            )?;
            stmt.query_map(params![from], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .collect::<Result<_, _>>()?
        };
        for (page_id, ws, proj, fm_str, created_at) in rows {
            let fm: serde_json::Value = serde_json::from_str(&fm_str).unwrap_or_default();
            let names = ai_memory_core::frontmatter_entity_names(&fm);
            if names.is_empty() {
                continue;
            }
            let mut page_gained_a_link = false;
            for name in names {
                let entity_id: Vec<u8> = tx.query_row(
                    "INSERT INTO entities (id, workspace_id, project_id, name, created_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5) \
                     ON CONFLICT (workspace_id, project_id, name) DO UPDATE SET name = excluded.name \
                     RETURNING id",
                    params![EntityId::new().as_bytes(), &ws, &proj, name, created_at],
                    |row| row.get(0),
                )?;
                let inserted = tx.execute(
                    "INSERT INTO entity_page_links (entity_id, page_id, valid_from) \
                     VALUES (?1, ?2, ?3) \
                     ON CONFLICT (entity_id, page_id) DO NOTHING",
                    params![entity_id, &page_id, created_at],
                )?;
                if inserted > 0 {
                    summary.links_added += 1;
                    page_gained_a_link = true;
                }
            }
            if page_gained_a_link {
                summary.pages_backfilled += 1;
            }
        }
    }
    tx.commit()?;
    save_backfill_watermark_if_advanced(conn, "pages", "entity_pages", watermark)?;
    Ok(summary)
}

/// Default batch size for [`backfill_page_windows`]: rows updated (and WAL
/// pages accumulated) per transaction before the checkpoint truncates the
/// log. Bounds peak `-wal` to a small multiple of this many two-column
/// updates regardless of total store size.
pub const PAGE_WINDOW_BACKFILL_BATCH: usize = 5_000;

/// What a [`backfill_page_windows`] pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PageWindowBackfillSummary {
    /// Page versions whose `valid_from`/`valid_to` window was written.
    pub pages_backfilled: u64,
    /// Batched transactions committed (each followed by a WAL checkpoint).
    pub batches: u64,
}

/// Chunked, resumable, WAL-bounded backfill of page ingestion windows
/// (`valid_from`/`valid_to`) — the reshaped V62 (issue #776).
///
/// V62 adds the two columns and their index as cheap DDL; this reconstructs
/// the windows the original in-migration `UPDATE`s produced, but in bounded
/// batches instead of one multi-hour transaction that grew the WAL to the
/// size of the database. End state is byte-identical to the original V62:
///   * `valid_from` = the version's own `created_at`.
///   * `valid_to` = the earliest successor's `created_at` when one exists.
///   * else, for a superseded (`is_latest = 0`) version with no successor,
///     `COALESCE(superseded_at, MIN(entity_page_links.superseded_at),
///     updated_at)`.
///   * else NULL (a latest version with no successor stays open).
///
/// The window is derived purely from immutable columns this pass never
/// mutates (`created_at`, `supersedes`, `superseded_at`, `updated_at`,
/// `is_latest`, `entity_page_links.superseded_at`), so batching cannot
/// change the result and interruption is safe: the cursor is simply "pages
/// whose `valid_from` is still NULL", which shrinks monotonically as
/// batches commit and re-running converges. A store already backfilled
/// (every page has a non-NULL `valid_from` — the state after the original
/// V62) finds no candidates and returns immediately without writing.
pub fn backfill_page_windows(conn: &mut Connection) -> StoreResult<PageWindowBackfillSummary> {
    backfill_page_windows_in_batches(conn, PAGE_WINDOW_BACKFILL_BATCH)
}

/// [`backfill_page_windows`] with an explicit batch size (tests use a tiny
/// batch to exercise the resume cursor and checkpoint cadence at scale).
pub fn backfill_page_windows_in_batches(
    conn: &mut Connection,
    batch: usize,
) -> StoreResult<PageWindowBackfillSummary> {
    let batch = batch.max(1);
    let mut summary = PageWindowBackfillSummary::default();

    let watermark = load_backfill_watermark(conn, "page_windows")?;
    let from = match watermark {
        Some(w) if w == i64::MAX => return Ok(summary),
        Some(w) => w + 1,
        None => i64::MIN,
    };

    // Cheap up-front cursor size. On an already-migrated store this is 0 and
    // the loop below exits on its first empty batch without any write.
    let remaining: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pages WHERE rowid >= ?1 AND valid_from IS NULL",
        params![from],
        |row| row.get(0),
    )?;
    if remaining == 0 {
        save_backfill_watermark_if_advanced(conn, "pages", "page_windows", watermark)?;
        return Ok(summary);
    }
    tracing::info!(
        pages = remaining,
        batch,
        "page ingestion-window backfill starting (V62, #776)"
    );

    loop {
        let tx = conn.transaction()?;
        // Batch by `rowid`, not `id`: `pages.id` is a BLOB, and rowid is a
        // stable INTEGER handle that also lets synthetic fixtures use integer
        // keys. The cursor ("valid_from IS NULL") shrinks as batches commit.
        let rowids: Vec<i64> = {
            let mut stmt =
                tx.prepare("SELECT rowid FROM pages WHERE valid_from IS NULL LIMIT ?1")?;
            stmt.query_map(params![batch as i64], |row| row.get(0))?
                .collect::<Result<_, _>>()?
        };
        if rowids.is_empty() {
            tx.commit()?;
            break;
        }

        let placeholders = std::iter::repeat_n("?", rowids.len())
            .collect::<Vec<_>>()
            .join(",");
        // One statement sets both columns for the batch, folding the original
        // V62's three sequential `UPDATE`s into an equivalent CASE (see the
        // rule list on `backfill_page_windows`). Scoped to this batch's rows;
        // the correlated subqueries still read the full `pages` table, so a
        // successor in another batch is accounted for regardless of order.
        let sql = format!(
            "UPDATE pages SET \
                 valid_from = created_at, \
                 valid_to = CASE \
                     WHEN EXISTS (SELECT 1 FROM pages s WHERE s.supersedes = pages.id) \
                         THEN (SELECT MIN(s.created_at) FROM pages s WHERE s.supersedes = pages.id) \
                     WHEN is_latest = 0 \
                         THEN COALESCE( \
                             superseded_at, \
                             (SELECT MIN(l.superseded_at) FROM entity_page_links l \
                              WHERE l.page_id = pages.id), \
                             updated_at) \
                     ELSE NULL \
                 END \
             WHERE rowid IN ({placeholders})"
        );
        let updated = {
            let mut stmt = tx.prepare(&sql)?;
            stmt.execute(rusqlite::params_from_iter(rowids.iter()))?
        };
        tx.commit()?;

        // Truncate the WAL between batches so it never grows past one batch's
        // worth of pages, the whole point of the reshape.
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();

        summary.pages_backfilled += updated as u64;
        summary.batches += 1;
        tracing::info!(
            done = summary.pages_backfilled,
            remaining = remaining.saturating_sub(summary.pages_backfilled as i64),
            batches = summary.batches,
            "page ingestion-window backfill progress"
        );
    }

    tracing::info!(
        pages = summary.pages_backfilled,
        batches = summary.batches,
        "page ingestion-window backfill complete"
    );
    Ok(summary)
}

pub(crate) fn upsert_page_in_tx(
    tx: &rusqlite::Transaction<'_>,
    page: &NewPage,
    now: i64,
    cap_to_prior_lineage: bool,
) -> StoreResult<PageId> {
    let path_search = path_search_text(page.path.as_str());
    let body_sha256: [u8; 32] = {
        let mut hasher = Sha256::new();
        hasher.update(page.body.as_bytes());
        hasher.finalize().into()
    };
    // OKF conformance at the single write choke point (docs/okf.md):
    // fill the deterministic keys, compare idempotency modulo the
    // per-version `generated.at`, and stamp `at` only when content
    // actually changed (below).
    let mut conformed = page.frontmatter_json.clone();
    ai_memory_core::okf::conform_frontmatter(page.path.as_str(), &mut conformed);
    let tier_str = page.tier.as_str();
    // A2 tier-down marker (V65). The `compacted: true` frontmatter mirror is
    // the single source of truth an A2 compaction rewrite carries in through
    // the wiki layer; the `compacted_at` column is derived from it here, at the
    // one write choke point, so the marker and the compacted body always land
    // in the same transaction (invariant: indexes commit with the data). A
    // normal write has no `compacted` key, so the column stays NULL and every
    // pre-A2 code path behaves exactly as before.
    let compacted_at: Option<i64> = conformed
        .get("compacted")
        .and_then(serde_json::Value::as_bool)
        .and_then(|flag| flag.then_some(now));

    let has_trust_class = has_trust_class_column(tx, "pages");
    let existing: Option<ExistingPageVersion> = if has_trust_class {
        tx.query_row(
            "SELECT id, body_sha256, frontmatter_json, title, tier, pinned, trust_class FROM pages \
             WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND is_latest = 1",
            params![
                page.workspace_id.as_bytes(),
                page.project_id.as_bytes(),
                page.path.as_str(),
            ],
            |row| {
                let trust_str: String = row.get(6)?;
                Ok(ExistingPageVersion {
                    id: row.get(0)?,
                    body_sha256: row.get(1)?,
                    frontmatter_json: row.get(2)?,
                    title: row.get(3)?,
                    tier: row.get(4)?,
                    pinned: row.get(5)?,
                    trust_class: parse_trust_class_str(&trust_str),
                })
            },
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT id, body_sha256, frontmatter_json, title, tier, pinned FROM pages \
             WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND is_latest = 1",
            params![
                page.workspace_id.as_bytes(),
                page.project_id.as_bytes(),
                page.path.as_str(),
            ],
            |row| {
                Ok(ExistingPageVersion {
                    id: row.get(0)?,
                    body_sha256: row.get(1)?,
                    frontmatter_json: row.get(2)?,
                    title: row.get(3)?,
                    tier: row.get(4)?,
                    pinned: row.get(5)?,
                    trust_class: TrustClass::ModelGenerated,
                })
            },
        )
        .optional()?
    };

    if let Some(existing) = existing {
        let existing_fm: serde_json::Value =
            serde_json::from_str(&existing.frontmatter_json).unwrap_or_default();
        if existing.body_sha256 == body_sha256
            && ai_memory_core::okf::strip_generated_at(&existing_fm)
                == ai_memory_core::okf::strip_generated_at(&conformed)
            && existing.title == page.title
            && existing.tier == tier_str
            && existing.pinned == i64::from(page.pinned)
        {
            let unchanged_id = PageId::from_slice(&existing.id).map_err(StoreError::from)?;
            // The content short-circuit skips a new version row, but a
            // reconsolidation from a different session still cites the
            // page it reaffirmed (P2, docs/design-hindsight-borrowings.md
            // §3) — record the evidence against the still-current id.
            insert_evidence_in_tx(tx, &unchanged_id, page, now)?;
            if has_trust_class {
                let mut folded = existing.trust_class;
                if let Some(explicit) = page.trust_class {
                    folded = TrustClass::least_trusted(folded, explicit);
                }
                if let Some(sources_trust) = page_sources_trust_class_in_tx(tx, &unchanged_id)? {
                    folded = TrustClass::least_trusted(folded, sources_trust);
                }
                if folded != existing.trust_class {
                    tx.execute(
                        "UPDATE pages SET trust_class = ?1 WHERE id = ?2",
                        params![folded.as_str(), unchanged_id.as_bytes()],
                    )?;
                }
            }
            return Ok(unchanged_id);
        }
        let frontmatter_str = stamped_frontmatter(conformed, now)?;
        let new_id = PageId::new();
        // Citationless rewrites (`page.trust_class == None` and no
        // `page_sources`) inherit the superseded version's trust class so a
        // patch or automated rewrite cannot launder `tool_result` into
        // `operator_authored` (#2164). Non-escalating writes also cap any
        // explicit `page.trust_class` against the superseded version's class
        // so an unattributed MCP full-page overwrite cannot escalate it.
        let initial_trust = if cap_to_prior_lineage {
            match page.trust_class {
                Some(explicit) => TrustClass::least_trusted(explicit, existing.trust_class),
                None => existing.trust_class,
            }
        } else {
            page.trust_class.unwrap_or(existing.trust_class)
        };
        // The page-grain ingestion window closes in the same statement,
        // same instant (issue #656, docs/design-page-ingestion-windows.md).
        tx.execute(
            "UPDATE pages SET is_latest = 0, valid_to = ?2 WHERE id = ?1",
            params![&existing.id, now],
        )?;
        // Close the superseded version's entity-link windows at the new
        // version's birth instant (docs/temporal.md).
        tx.execute(
            "UPDATE entity_page_links SET superseded_at = ?2 \
             WHERE page_id = ?1 AND superseded_at IS NULL",
            params![&existing.id, now],
        )?;
        if has_trust_class {
            tx.execute(
                "INSERT INTO pages \
                 (id, workspace_id, project_id, path, path_search, title, tier, body, body_sha256, \
                  frontmatter_json, is_latest, supersedes, pinned, author_id, \
                  created_at, updated_at, expires_at, valid_from, compacted_at, trust_class) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11, ?12, ?13, ?14, ?14, ?15, ?14, ?16, ?17)",
                params![
                    new_id.as_bytes(),
                    page.workspace_id.as_bytes(),
                    page.project_id.as_bytes(),
                    page.path.as_str(),
                    path_search,
                    page.title,
                    tier_str,
                    page.body,
                    body_sha256.as_slice(),
                    frontmatter_str,
                    &existing.id,
                    i64::from(page.pinned),
                    page.author_id.map(|id| id.as_bytes().to_vec()),
                    now,
                    page.expires_at.map(|ts| ts.as_microsecond()),
                    compacted_at,
                    initial_trust.as_str(),
                ],
            )?;
        } else {
            tx.execute(
                "INSERT INTO pages \
                 (id, workspace_id, project_id, path, path_search, title, tier, body, body_sha256, \
                  frontmatter_json, is_latest, supersedes, pinned, author_id, \
                  created_at, updated_at, expires_at, valid_from, compacted_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11, ?12, ?13, ?14, ?14, ?15, ?14, ?16)",
                params![
                    new_id.as_bytes(),
                    page.workspace_id.as_bytes(),
                    page.project_id.as_bytes(),
                    page.path.as_str(),
                    path_search,
                    page.title,
                    tier_str,
                    page.body,
                    body_sha256.as_slice(),
                    frontmatter_str,
                    &existing.id,
                    i64::from(page.pinned),
                    page.author_id.map(|id| id.as_bytes().to_vec()),
                    now,
                    page.expires_at.map(|ts| ts.as_microsecond()),
                    compacted_at,
                ],
            )?;
        }
        index_page_cjk(
            tx,
            tx.last_insert_rowid(),
            &page.title,
            &page.body,
            &path_search,
        )?;
        replace_links_in_tx(tx, &new_id, page)?;
        attach_entities_in_tx(tx, &new_id, page, now)?;
        refresh_incoming_links_for_path(tx, page, &new_id)?;
        insert_evidence_in_tx(tx, &new_id, page, now)?;
        if has_trust_class && let Some(sources_trust) = page_sources_trust_class_in_tx(tx, &new_id)?
        {
            let final_trust = if cap_to_prior_lineage {
                TrustClass::least_trusted(sources_trust, initial_trust)
            } else {
                match page.trust_class {
                    Some(explicit) => TrustClass::least_trusted(sources_trust, explicit),
                    None => sources_trust,
                }
            };
            if final_trust != initial_trust {
                tx.execute(
                    "UPDATE pages SET trust_class = ?1 WHERE id = ?2",
                    params![final_trust.as_str(), new_id.as_bytes()],
                )?;
            }
        }
        audit(
            tx,
            "supersede_page",
            Some(page.workspace_id.as_bytes()),
            Some(page.project_id.as_bytes()),
            Some(new_id.as_bytes()),
            page.author_id
                .as_ref()
                .map(ai_memory_core::UserId::as_bytes),
            now,
        )?;
        return Ok(new_id);
    }
    if let Some(existing) = colliding_live_path(tx, page)? {
        return Err(StoreError::PagePathCollides {
            requested: page.path.as_str().to_owned(),
            existing,
        });
    }
    // Tombstone resurrection (#929). A tombstone is any `is_latest = 0` row
    // with `superseded_at` set — decay eviction and the reconcile-delete
    // safety net both mark one this way, and they are deliberately
    // indistinguishable here (docs/okf.md): both are "the store believes
    // this path has no file", and both deserve the same resurrection
    // behavior if a fresh write proves that belief wrong.
    //
    // Without this, a fresh write at a tombstoned path started a brand-new,
    // disconnected chain (`supersedes = NULL`), leaving the OLD chain an
    // unreachable orphan. For a reconcile tombstone that "no chain has a
    // successor" is exactly what made it eligible for
    // `hard_delete_decayed_page_chain`'s recursive walk — so a false
    // positive that self-healed (the file came back) still got permanently
    // hard-deleted ~`hard_delete_after_days` later, contradicting the
    // safety net's own "never destroys anything" premise.
    //
    // The fix re-links the new version onto the tombstoned chain via
    // `supersedes`, exactly like an ordinary edit supersedes the page it
    // replaces, and clears the old row's `superseded_at`. That second step
    // is what actually protects it: `decay_tombstones_before` and
    // `hard_delete_decayed_page_chain` both key their eligibility on
    // `superseded_at IS NOT NULL` — an ordinary supersession-chain member
    // never sets it, which is the existing mechanism that keeps normal
    // history off the aged-tombstone sweep. Clearing it here puts the
    // resurrected row under that exact same protection, rather than
    // inventing a new one. `valid_to` is left as the tombstone wrote it
    // (the instant the page actually went missing), not bumped to `now`.
    let tombstone = most_recent_tombstone_at_path(tx, page)?;
    let tombstone_trust = if has_trust_class {
        tombstone
            .as_ref()
            .and_then(|tombstone_id| {
                tx.query_row(
                    "SELECT trust_class FROM pages WHERE id = ?1",
                    params![tombstone_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .ok()
                .flatten()
            })
            .map(|raw| parse_trust_class_str(&raw))
    } else {
        None
    };
    if let Some(tombstone_id) = &tombstone {
        tx.execute(
            "UPDATE pages SET superseded_at = NULL WHERE id = ?1",
            params![tombstone_id],
        )?;
    }
    let frontmatter_str = stamped_frontmatter(conformed, now)?;
    let new_id = PageId::new();
    let initial_trust = if cap_to_prior_lineage {
        let prior_lineage_trust = match tombstone_trust {
            Some(prior) => Some(prior),
            None if has_trust_class => deleted_page_trust_at_path(tx, page)?,
            None => None,
        };
        match (page.trust_class, prior_lineage_trust) {
            (Some(explicit), Some(prior)) => TrustClass::least_trusted(explicit, prior),
            (Some(explicit), None) => explicit,
            (None, Some(prior)) => prior,
            (None, None) => TrustClass::ModelGenerated,
        }
    } else {
        page.trust_class
            .unwrap_or_else(|| tombstone_trust.unwrap_or(TrustClass::ModelGenerated))
    };
    if has_trust_class {
        tx.execute(
            "INSERT INTO pages \
             (id, workspace_id, project_id, path, path_search, title, tier, body, body_sha256, \
              frontmatter_json, is_latest, supersedes, pinned, author_id, created_at, updated_at, \
              expires_at, valid_from, compacted_at, trust_class) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11, ?12, ?13, ?14, ?14, ?15, ?14, ?16, ?17)",
            params![
                new_id.as_bytes(),
                page.workspace_id.as_bytes(),
                page.project_id.as_bytes(),
                page.path.as_str(),
                path_search,
                page.title,
                tier_str,
                page.body,
                body_sha256.as_slice(),
                frontmatter_str,
                tombstone,
                i64::from(page.pinned),
                page.author_id.map(|id| id.as_bytes().to_vec()),
                now,
                page.expires_at.map(|ts| ts.as_microsecond()),
                compacted_at,
                initial_trust.as_str(),
            ],
        )?;
    } else {
        tx.execute(
            "INSERT INTO pages \
             (id, workspace_id, project_id, path, path_search, title, tier, body, body_sha256, \
              frontmatter_json, is_latest, supersedes, pinned, author_id, created_at, updated_at, \
              expires_at, valid_from, compacted_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11, ?12, ?13, ?14, ?14, ?15, ?14, ?16)",
            params![
                new_id.as_bytes(),
                page.workspace_id.as_bytes(),
                page.project_id.as_bytes(),
                page.path.as_str(),
                path_search,
                page.title,
                tier_str,
                page.body,
                body_sha256.as_slice(),
                frontmatter_str,
                tombstone,
                i64::from(page.pinned),
                page.author_id.map(|id| id.as_bytes().to_vec()),
                now,
                page.expires_at.map(|ts| ts.as_microsecond()),
                compacted_at,
            ],
        )?;
    }
    index_page_cjk(
        tx,
        tx.last_insert_rowid(),
        &page.title,
        &page.body,
        &path_search,
    )?;
    replace_links_in_tx(tx, &new_id, page)?;
    attach_entities_in_tx(tx, &new_id, page, now)?;
    refresh_incoming_links_for_path(tx, page, &new_id)?;
    insert_evidence_in_tx(tx, &new_id, page, now)?;
    if has_trust_class && let Some(sources_trust) = page_sources_trust_class_in_tx(tx, &new_id)? {
        let final_trust = if cap_to_prior_lineage {
            TrustClass::least_trusted(sources_trust, initial_trust)
        } else {
            match page.trust_class {
                Some(explicit) => TrustClass::least_trusted(sources_trust, explicit),
                None => sources_trust,
            }
        };
        if final_trust != initial_trust {
            tx.execute(
                "UPDATE pages SET trust_class = ?1 WHERE id = ?2",
                params![final_trust.as_str(), new_id.as_bytes()],
            )?;
        }
    }
    audit(
        tx,
        if tombstone.is_some() {
            "resurrect_tombstoned_page"
        } else {
            "create_page"
        },
        Some(page.workspace_id.as_bytes()),
        Some(page.project_id.as_bytes()),
        Some(new_id.as_bytes()),
        page.author_id
            .as_ref()
            .map(ai_memory_core::UserId::as_bytes),
        now,
    )?;
    Ok(new_id)
}

/// The most recently tombstoned row at `page`'s path, if any: the newest
/// `is_latest = 0` version with `superseded_at` set (decay eviction or the
/// reconcile-delete safety net — see the resurrection comment in
/// [`upsert_page_in_tx`]). At most one row can match at a time in practice
/// (resurrecting one clears its `superseded_at`), but the ordering makes the
/// choice well-defined even if that invariant is ever violated.
fn most_recent_tombstone_at_path(
    tx: &rusqlite::Transaction<'_>,
    page: &NewPage,
) -> StoreResult<Option<Vec<u8>>> {
    Ok(tx
        .query_row(
            "SELECT id FROM pages \
             WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 \
               AND is_latest = 0 AND superseded_at IS NOT NULL \
             ORDER BY superseded_at DESC LIMIT 1",
            params![
                page.workspace_id.as_bytes(),
                page.project_id.as_bytes(),
                page.path.as_str(),
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?)
}

fn portable_key_lineage_digest(
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    path: &str,
) -> String {
    use std::fmt::Write as _;
    let portable_key = ai_memory_core::portable_page_key(path);
    let mut hasher = Sha256::new();
    hasher.update(workspace_id.as_bytes());
    hasher.update(project_id.as_bytes());
    hasher.update(portable_key.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Least-trusted `trust_class` recorded across hard page deletions at
/// `(workspace_id, project_id, path)` in `audit_log` (from [`delete_page`],
/// [`delete_page_if_latest`], or [`hard_delete_decayed_page_chain`]), without
/// storing plaintext page paths in `audit_log` (#2600).
fn deleted_page_trust_at_coords(
    conn: &Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    path: &str,
) -> StoreResult<Option<TrustClass>> {
    let key_digest = portable_key_lineage_digest(workspace_id, project_id, path);
    let mut stmt = conn.prepare_cached(
        "SELECT json_extract(detail, '$.trust_class') \
         FROM audit_log \
         WHERE op IN ('delete_page', 'hard_delete_decayed') \
           AND workspace_id = ?1 \
           AND project_id = ?2 \
           AND json_extract(detail, '$.portable_key_sha256') = ?3",
    )?;
    let rows = stmt.query_map(
        params![workspace_id.as_bytes(), project_id.as_bytes(), key_digest,],
        |row| row.get::<_, Option<String>>(0),
    )?;
    let mut classes = Vec::new();
    for row in rows {
        if let Some(raw) = row? {
            classes.push(parse_trust_class_str(&raw));
        }
    }
    Ok(TrustClass::least_trusted_of(classes))
}

/// Resolve the bounded [`TrustClass`] for a git checkpoint at
/// `(workspace_id, project_id, path)` (#2600):
///
/// 1. Match surviving/superseded/tombstoned `pages` rows at that 3-tuple with
///    the same `body_sha256` in specificity order:
///    - exact `generated.at` + conformed `strip_generated_at` frontmatter;
///    - conformed `strip_generated_at` frontmatter (e.g. hand-edited file
///      without `generated.at` or pre-OKF checkpoint);
///    - `body_sha256` match at `(workspace_id, project_id, path)` —
///      taking [`TrustClass::least_trusted_of`] across rows in the winning tier.
/// 2. When no `pages` row matches `body_sha256` (e.g. hard-deleted page or an
///    unindexed raw git commit), return [`TrustClass::least_trusted_of`] over
///    `[ModelGenerated] ∪ surviving_pages_trust_at_path ∪ deleted_audit_trust_at_path`,
///    so a deleted `ToolResult` page stays `ToolResult` and an unknown or
///    deleted `OperatorAuthored` checkpoint falls back to `ModelGenerated`
///    (never minting `OperatorAuthored` without a surviving `OperatorAuthored`
///    version row).
pub(crate) fn resolve_checkpoint_trust_class(
    conn: &Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    path: &PagePath,
    frontmatter: &serde_json::Value,
    body: &str,
) -> StoreResult<TrustClass> {
    if !has_trust_class_column(conn, "pages") {
        return Ok(TrustClass::ModelGenerated);
    }
    let body_sha256: [u8; 32] = {
        let mut hasher = Sha256::new();
        hasher.update(body.as_bytes());
        hasher.finalize().into()
    };
    let checkpoint_at = ai_memory_core::okf::generated_at(frontmatter);
    let mut conformed = frontmatter.clone();
    ai_memory_core::okf::conform_frontmatter(path.as_str(), &mut conformed);
    let stripped_fm = ai_memory_core::okf::strip_generated_at(&conformed);

    let mut stmt = conn.prepare_cached(
        "SELECT frontmatter_json, trust_class FROM pages \
         WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND body_sha256 = ?4",
    )?;
    let rows = stmt.query_map(
        params![
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            path.as_str(),
            body_sha256.as_slice(),
        ],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )?;

    let mut tier1_exact = Vec::new();
    let mut tier2_stripped = Vec::new();
    let mut tier3_body = Vec::new();

    for row in rows {
        let (fm_str, tc_str) = row?;
        let tc = parse_trust_class_str(&tc_str);
        tier3_body.push(tc);

        if let Ok(mut row_fm) = serde_json::from_str::<serde_json::Value>(&fm_str) {
            let row_at = ai_memory_core::okf::generated_at(&row_fm).map(str::to_owned);
            ai_memory_core::okf::conform_frontmatter(path.as_str(), &mut row_fm);
            if ai_memory_core::okf::strip_generated_at(&row_fm) == stripped_fm {
                tier2_stripped.push(tc);
                if checkpoint_at.is_some() && row_at.as_deref() == checkpoint_at {
                    tier1_exact.push(tc);
                }
            }
        }
    }

    if let Some(tc) = TrustClass::least_trusted_of(tier1_exact) {
        return Ok(tc);
    }
    if let Some(tc) = TrustClass::least_trusted_of(tier2_stripped) {
        return Ok(tc);
    }
    if let Some(tc) = TrustClass::least_trusted_of(tier3_body) {
        return Ok(tc);
    }

    let mut fallback = vec![TrustClass::ModelGenerated];
    {
        let mut surviving_stmt = conn.prepare_cached(
            "SELECT trust_class FROM pages \
             WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3",
        )?;
        let surviving = surviving_stmt.query_map(
            params![
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                path.as_str(),
            ],
            |row| row.get::<_, String>(0),
        )?;
        for tc_str in surviving {
            fallback.push(parse_trust_class_str(&tc_str?));
        }
    }
    if let Some(deleted_tc) =
        deleted_page_trust_at_coords(conn, workspace_id, project_id, path.as_str())?
    {
        fallback.push(deleted_tc);
    }
    Ok(TrustClass::least_trusted_of(fallback).unwrap_or(TrustClass::ModelGenerated))
}

fn deleted_page_trust_at_path(
    tx: &rusqlite::Transaction<'_>,
    page: &NewPage,
) -> StoreResult<Option<TrustClass>> {
    deleted_page_trust_at_coords(tx, page.workspace_id, page.project_id, page.path.as_str())
}

/// The live page this create would share a file with on a case-folding or
/// normalizing filesystem, if any.
///
/// Runs on creates only: a supersede targets a path that already has its own
/// row, so it cannot introduce a pair that did not exist before. That keeps
/// the scan off the rewrite-heavy path, where it would repeat for every
/// consolidation pass over the same page.
fn colliding_live_path(
    tx: &rusqlite::Transaction<'_>,
    page: &NewPage,
) -> StoreResult<Option<String>> {
    let key = ai_memory_core::portable_page_key(page.path.as_str());
    let mut stmt = tx.prepare_cached(
        "SELECT path FROM pages \
         WHERE workspace_id = ?1 AND project_id = ?2 AND is_latest = 1 AND path <> ?3",
    )?;
    let mut rows = stmt.query(params![
        page.workspace_id.as_bytes(),
        page.project_id.as_bytes(),
        page.path.as_str(),
    ])?;
    while let Some(row) = rows.next()? {
        let candidate: String = row.get(0)?;
        if ai_memory_core::portable_page_key(&candidate) == key {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// Attach the normalized entity set to a new page version (V38). Entity
/// rows are shared within one project; links stay attached to immutable
/// page versions and latest-page filtering controls retrieval.
fn attach_entities_in_tx(
    tx: &rusqlite::Transaction<'_>,
    page_id: &PageId,
    page: &NewPage,
    version_created_at: i64,
) -> StoreResult<()> {
    if page.entities.is_empty() {
        return Ok(());
    }
    let now = Timestamp::now().as_microsecond();
    // Defence in depth: the wiki layer normalises on the way in, but the
    // store is the last gate before the UNIQUE(name) constraint.
    for name in ai_memory_core::normalize_entities(&page.entities) {
        let entity_id: Vec<u8> = tx.query_row(
            "INSERT INTO entities (id, workspace_id, project_id, name, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT (workspace_id, project_id, name) DO UPDATE SET name = excluded.name \
             RETURNING id",
            params![
                EntityId::new().as_bytes(),
                page.workspace_id.as_bytes(),
                page.project_id.as_bytes(),
                name,
                now,
            ],
            |row| row.get(0),
        )?;
        // Bi-temporal-lite (docs/temporal.md): the link's window opens
        // when its page version was created and stays open until the
        // version is superseded (closed in `upsert_page_in_tx`).
        tx.execute(
            "INSERT INTO entity_page_links (entity_id, page_id, valid_from) \
             VALUES (?1, ?2, ?3) \
             ON CONFLICT (entity_id, page_id) DO NOTHING",
            params![entity_id, page_id.as_bytes(), version_created_at],
        )?;
    }
    Ok(())
}

fn replace_links_in_tx(
    tx: &rusqlite::Transaction<'_>,
    from_page_id: &PageId,
    page: &NewPage,
) -> StoreResult<()> {
    tx.execute(
        "DELETE FROM links WHERE from_page_id = ?1",
        params![from_page_id.as_bytes()],
    )?;

    let mut seen = BTreeSet::new();
    for link in &page.links {
        // The relation joins the dedupe key (and the table's PK): a
        // typed edge and a plain reference to the same target are two
        // different rows, mirroring `link_type` in the schema.
        let to_workspace = link_workspace_name(link);
        let key = (
            to_workspace.map(str::to_owned),
            link.project.clone(),
            link.path.as_str().to_string(),
            link.relation,
        );
        if !seen.insert(key) {
            continue;
        }
        let to_page_id = latest_page_id_for_link(tx, &page.workspace_id, &page.project_id, link)?;
        let to_page_blob = to_page_id.as_ref().map(|id| &id.as_bytes()[..]);
        tx.execute(
            "INSERT INTO links \
                 (from_page_id, to_page_id, to_workspace, to_project, to_path, link_type) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                from_page_id.as_bytes(),
                to_page_blob,
                to_workspace,
                link.project,
                link.path.as_str(),
                link.relation
                    .map_or("references", ai_memory_core::Relation::as_str),
            ],
        )?;
    }
    Ok(())
}

/// Record a page write's evidence sources (P2,
/// docs/design-hindsight-borrowings.md §3), in the same transaction as the
/// page upsert. `INSERT OR IGNORE` on the `(page_id, source_kind,
/// source_id)` PK makes re-citing the same source a no-op — a session that
/// reconsolidates the same path twice does not inflate the count. Empty
/// `evidence` (every pre-2.2 caller) inserts nothing.
fn insert_evidence_in_tx(
    tx: &rusqlite::Transaction<'_>,
    page_id: &PageId,
    page: &NewPage,
    now: i64,
) -> StoreResult<()> {
    for e in &page.evidence {
        tx.execute(
            "INSERT OR IGNORE INTO page_evidence (page_id, source_kind, source_id, created_at) \
             VALUES (?1, ?2, ?3, ?4)",
            params![page_id.as_bytes(), e.kind.as_str(), e.source_id, now],
        )?;
        insert_page_sources_in_tx(tx, page_id, page, e, now)?;
    }
    Ok(())
}

/// Record which observations a session citation says the page was compiled
/// from (`page_sources`, V112, #2164), in the page-upsert transaction.
///
/// The rows take the page's own coordinate, and an observation is recorded
/// only when it belongs to the cited session inside that same workspace and
/// project. A listed id that is unknown, belongs to another session or sits
/// in another project is skipped: a write can never make a page name an
/// observation its project does not hold. `INSERT OR IGNORE` on the
/// `(page_id, observation_id)` key makes a repeated compile of an unchanged
/// version add only the sources it had not named yet.
fn insert_page_sources_in_tx(
    tx: &rusqlite::Transaction<'_>,
    page_id: &PageId,
    page: &NewPage,
    evidence: &PageEvidence,
    now: i64,
) -> StoreResult<()> {
    if evidence.kind != PageEvidenceKind::Session {
        return Ok(());
    }
    // `source_id` is opaque to `page_evidence`; here it has to be the session
    // the observations belong to, so anything else records no source.
    let Ok(session_id) = evidence.source_id.parse::<SessionId>() else {
        return Ok(());
    };
    match &evidence.observations {
        SourceObservations::Unrecorded => {}
        SourceObservations::Listed(observation_ids) => {
            let mut stmt = tx.prepare_cached(
                "INSERT OR IGNORE INTO page_sources \
                     (workspace_id, project_id, page_id, observation_id, created_at) \
                 SELECT o.workspace_id, o.project_id, ?1, o.id, ?2 FROM observations o \
                 WHERE o.id = ?3 AND o.session_id = ?4 \
                   AND o.workspace_id = ?5 AND o.project_id = ?6",
            )?;
            for observation_id in observation_ids {
                stmt.execute(params![
                    page_id.as_bytes(),
                    now,
                    observation_id.as_bytes(),
                    session_id.as_bytes(),
                    page.workspace_id.as_bytes(),
                    page.project_id.as_bytes(),
                ])?;
            }
        }
        SourceObservations::WholeSession => {
            tx.execute(
                "INSERT OR IGNORE INTO page_sources \
                     (workspace_id, project_id, page_id, observation_id, created_at) \
                 SELECT o.workspace_id, o.project_id, ?1, o.id, ?2 FROM observations o \
                 WHERE o.session_id = ?3 AND o.workspace_id = ?4 AND o.project_id = ?5",
                params![
                    page_id.as_bytes(),
                    now,
                    session_id.as_bytes(),
                    page.workspace_id.as_bytes(),
                    page.project_id.as_bytes(),
                ],
            )?;
        }
    }
    Ok(())
}

/// Least-trusted `observations.trust_class` among the `page_sources` rows
/// recorded for `page_id` in this transaction, or `None` when `page_id` has
/// no `page_sources` rows whose observation is still present (#2164).
fn page_sources_trust_class_in_tx(
    tx: &rusqlite::Transaction<'_>,
    page_id: &PageId,
) -> StoreResult<Option<TrustClass>> {
    let rank: Option<i64> = tx.query_row(
        "SELECT MIN(CASE o.trust_class \
             WHEN 'tool_result' THEN 0 \
             WHEN 'model_generated' THEN 1 \
             ELSE 2 \
         END) \
         FROM page_sources ps \
         JOIN observations o ON o.id = ps.observation_id \
         WHERE ps.page_id = ?1",
        params![page_id.as_bytes()],
        |row| row.get(0),
    )?;
    Ok(rank.map(trust_class_from_rank))
}

/// Workspace recorded on a scoped link. A project-only `[[_global:path]]`
/// qualifier has no workspace in the source, but the reserved preferences
/// project lives in [`ai_memory_core::DEFAULT_WORKSPACE_NAME`] (issue #1042).
fn link_workspace_name(link: &LinkTarget) -> Option<&str> {
    match (link.workspace.as_deref(), link.project.as_deref()) {
        (None, Some(ai_memory_core::GLOBAL_SCOPE_PROJECT)) => {
            Some(ai_memory_core::DEFAULT_WORKSPACE_NAME)
        }
        (name, _) => name,
    }
}

/// Resolve a link target to the latest page id it points at, or `None` if the
/// target workspace / project / page does not exist yet (an unresolved forward
/// link). A bare link resolves within the source page's own project; a
/// `[[project:path]]` / `[[workspace/project:path]]` link resolves against the
/// named project (same workspace when only the project is given). A project-only
/// `[[_global:path]]` link always resolves in the default workspace.
fn latest_page_id_for_link(
    tx: &rusqlite::Transaction<'_>,
    source_workspace: &WorkspaceId,
    source_project: &ProjectId,
    link: &LinkTarget,
) -> StoreResult<Option<PageId>> {
    let (workspace_blob, project_blob): (Vec<u8>, Vec<u8>) = match &link.project {
        None => (
            source_workspace.as_bytes().to_vec(),
            source_project.as_bytes().to_vec(),
        ),
        Some(project_name) => {
            let workspace_blob: Vec<u8> = match link_workspace_name(link) {
                None => source_workspace.as_bytes().to_vec(),
                Some(workspace_name) => {
                    let found: Option<Vec<u8>> = tx
                        .query_row(
                            "SELECT id FROM workspaces WHERE name = ?1",
                            params![workspace_name],
                            |row| row.get(0),
                        )
                        .optional()?;
                    match found {
                        Some(id) => id,
                        None => return Ok(None),
                    }
                }
            };
            let project_blob: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT id FROM projects WHERE workspace_id = ?1 AND name = ?2",
                    params![workspace_blob, project_name],
                    |row| row.get(0),
                )
                .optional()?;
            match project_blob {
                Some(id) => (workspace_blob, id),
                None => return Ok(None),
            }
        }
    };

    let bytes: Option<Vec<u8>> = tx
        .query_row(
            "SELECT id FROM pages \
             WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND is_latest = 1",
            params![workspace_blob, project_blob, link.path.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    bytes
        .map(|bytes| PageId::from_slice(&bytes).map_err(StoreError::from))
        .transpose()
}

/// Re-resolve every project-only cross-project link whose source page lives in
/// `from_workspace` or `to_workspace`, so a true-move's live graph matches a
/// clean reindex of the same Markdown (#2264).
///
/// A project-only `[[project:path]]` edge (`to_workspace IS NULL`, `to_project`
/// set) resolves against the source page's own workspace, so moving a project
/// between workspaces changes which page those edges point at: the moved
/// project's outgoing edges follow it to `to_workspace`, and edges in either
/// workspace that name the moved project gain or lose their target. Edges in
/// any other workspace are unaffected, which is why the scan is bounded to
/// these two. Bare same-project edges (`to_project` NULL, repointed by page id as
/// versions change) resolve the same before and after the move and are left
/// untouched, as are workspace-qualified edges that do not name the moved
/// project; those that do are handled by
/// [`reresolve_workspace_qualified_links_to_moved_project_in_tx`]. An edge whose destination is absent in the resolved
/// workspace becomes unresolved (`to_page_id` NULL), as a clean reindex would
/// leave it.
fn reresolve_project_only_links_after_move_in_tx(
    tx: &rusqlite::Transaction<'_>,
    from_workspace: &WorkspaceId,
    to_workspace: &WorkspaceId,
) -> StoreResult<()> {
    let mut stmt = tx.prepare(
        "SELECT l.rowid, p.workspace_id, p.project_id, l.to_project, l.to_path \
         FROM links l \
         JOIN pages p ON p.id = l.from_page_id \
         WHERE l.to_workspace IS NULL AND l.to_project IS NOT NULL \
           AND p.workspace_id IN (?1, ?2)",
    )?;
    let rows = stmt
        .query_map(
            params![from_workspace.as_bytes(), to_workspace.as_bytes()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for (rowid, ws_blob, proj_blob, to_project, to_path) in rows {
        let source_workspace = WorkspaceId::from_slice(&ws_blob)?;
        let source_project = ProjectId::from_slice(&proj_blob)?;
        let link = LinkTarget {
            workspace: None,
            project: Some(to_project),
            path: PagePath::new(to_path)?,
            relation: None,
        };
        let resolved = latest_page_id_for_link(tx, &source_workspace, &source_project, &link)?;
        tx.execute(
            "UPDATE links SET to_page_id = ?1 WHERE rowid = ?2",
            params![resolved.as_ref().map(|id| &id.as_bytes()[..]), rowid],
        )?;
    }
    Ok(())
}

/// Re-resolve every workspace-qualified link whose literal target names the
/// moved project, under either its old or its new workspace name (#2692).
///
/// A move keeps the project's pages' stable `PageId`s, so a
/// `[[<old-workspace>/<project>:path]]` edge keeps pointing at the moved page
/// although its literal coordinates no longer name it, and a
/// `[[<new-workspace>/<project>:path]]` edge written before the move stays
/// unresolved. A clean reindex resolves by literal coordinates, so do the same
/// here. Rows are selected by the link's target coordinates, never by the
/// source page's workspace: an observer in any third workspace can name the
/// moved project.
fn reresolve_workspace_qualified_links_to_moved_project_in_tx(
    tx: &rusqlite::Transaction<'_>,
    project_id: &ProjectId,
    from_workspace: &WorkspaceId,
    to_workspace: &WorkspaceId,
) -> StoreResult<()> {
    let workspace_name = |id: &WorkspaceId| -> StoreResult<String> {
        Ok(tx.query_row(
            "SELECT name FROM workspaces WHERE id = ?1",
            params![id.as_bytes()],
            |row| row.get(0),
        )?)
    };
    let from_name = workspace_name(from_workspace)?;
    let to_name = workspace_name(to_workspace)?;
    let project_name: String = tx.query_row(
        "SELECT name FROM projects WHERE id = ?1",
        params![project_id.as_bytes()],
        |row| row.get(0),
    )?;

    let mut stmt = tx.prepare(
        "SELECT l.rowid, p.workspace_id, p.project_id, l.to_workspace, l.to_path \
         FROM links l \
         JOIN pages p ON p.id = l.from_page_id \
         WHERE l.to_project = ?1 AND l.to_workspace IN (?2, ?3)",
    )?;
    let rows = stmt
        .query_map(params![project_name, from_name, to_name], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for (rowid, ws_blob, proj_blob, to_workspace_name, to_path) in rows {
        let source_workspace = WorkspaceId::from_slice(&ws_blob)?;
        let source_project = ProjectId::from_slice(&proj_blob)?;
        let link = LinkTarget {
            workspace: Some(to_workspace_name),
            project: Some(project_name.clone()),
            path: PagePath::new(to_path)?,
            relation: None,
        };
        let resolved = latest_page_id_for_link(tx, &source_workspace, &source_project, &link)?;
        tx.execute(
            "UPDATE links SET to_page_id = ?1 WHERE rowid = ?2",
            params![resolved.as_ref().map(|id| &id.as_bytes()[..]), rowid],
        )?;
    }
    Ok(())
}

/// Re-resolve every link whose literal target a project merge changes, so the
/// live graph matches a clean reindex of the merged Markdown (#2727).
///
/// The merge re-stamps the source's pages into the target and keeps their
/// `PageId`s, so no edge is rewritten on its own. A bare edge on a page now in
/// the target resolves against both halves, so a link from one half to a path
/// only the other held starts resolving. An edge naming the target reaches the
/// paths the source brought, and one naming the source reaches nothing: the
/// source has no pages left and is deleted next. Rows naming either project are
/// selected by the link's target coordinates, never by the linking page's
/// project, since any project can name them. A NULL-workspace edge resolves in
/// the linking page's own workspace (the default one for a legacy
/// `[[_global:path]]`), so those are re-resolved wherever they live; one in
/// another workspace gets its unchanged target back.
fn reresolve_links_after_merge_in_tx(
    tx: &rusqlite::Transaction<'_>,
    workspace_id: &WorkspaceId,
    source_project: &ProjectId,
    target_project: &ProjectId,
) -> StoreResult<()> {
    let workspace_name: String = tx.query_row(
        "SELECT name FROM workspaces WHERE id = ?1",
        params![workspace_id.as_bytes()],
        |row| row.get(0),
    )?;
    let project_name = |id: &ProjectId| -> StoreResult<String> {
        Ok(tx.query_row(
            "SELECT name FROM projects WHERE id = ?1",
            params![id.as_bytes()],
            |row| row.get(0),
        )?)
    };
    let source_name = project_name(source_project)?;
    let target_name = project_name(target_project)?;

    let mut stmt = tx.prepare(
        "SELECT l.rowid, p.workspace_id, p.project_id, l.to_workspace, l.to_project, l.to_path \
         FROM links l \
         JOIN pages p ON p.id = l.from_page_id \
         WHERE (l.to_project IS NULL AND p.workspace_id = ?1 AND p.project_id = ?2) \
            OR (l.to_project IN (?3, ?4) \
                AND (l.to_workspace IS NULL OR l.to_workspace = ?5))",
    )?;
    let rows = stmt
        .query_map(
            params![
                workspace_id.as_bytes(),
                target_project.as_bytes(),
                source_name,
                target_name,
                workspace_name,
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for (rowid, ws_blob, proj_blob, to_workspace, to_project, to_path) in rows {
        let from_workspace = WorkspaceId::from_slice(&ws_blob)?;
        let from_project = ProjectId::from_slice(&proj_blob)?;
        let link = LinkTarget {
            workspace: to_workspace,
            project: to_project,
            path: PagePath::new(to_path)?,
            relation: None,
        };
        let resolved = latest_page_id_for_link(tx, &from_workspace, &from_project, &link)?;
        tx.execute(
            "UPDATE links SET to_page_id = ?1 WHERE rowid = ?2",
            params![resolved.as_ref().map(|id| &id.as_bytes()[..]), rowid],
        )?;
    }
    Ok(())
}

fn refresh_incoming_links_for_path(
    tx: &rusqlite::Transaction<'_>,
    page: &NewPage,
    latest_page_id: &PageId,
) -> StoreResult<()> {
    // (1) Bare (same-project) links: from_page lives in this page's project and
    // the target carries no scope. Repoints all matches (not only unresolved):
    // a new page version changes the latest id, so resolved links must follow.
    tx.execute(
        "UPDATE links \
         SET to_page_id = ?1 \
         WHERE to_project IS NULL AND to_path = ?2 \
           AND EXISTS ( \
               SELECT 1 FROM pages from_page \
               WHERE from_page.id = links.from_page_id \
                 AND from_page.workspace_id = ?3 \
                 AND from_page.project_id = ?4 \
           )",
        params![
            latest_page_id.as_bytes(),
            page.path.as_str(),
            page.workspace_id.as_bytes(),
            page.project_id.as_bytes(),
        ],
    )?;

    // (2) Cross-project links naming this page's project by name. `to_workspace`
    // may be explicit (cross-workspace) or NULL (same workspace as the source).
    let project_name: Option<String> = tx
        .query_row(
            "SELECT name FROM projects WHERE id = ?1",
            params![page.project_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    let workspace_name: Option<String> = tx
        .query_row(
            "SELECT name FROM workspaces WHERE id = ?1",
            params![page.workspace_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    if let (Some(project_name), Some(workspace_name)) = (project_name, workspace_name) {
        tx.execute(
            "UPDATE links \
             SET to_page_id = ?1 \
             WHERE to_project = ?2 AND to_path = ?3 \
               AND ( \
                   to_workspace = ?4 \
                   OR ( \
                       to_workspace IS NULL \
                       AND EXISTS ( \
                           SELECT 1 FROM pages from_page \
                           WHERE from_page.id = links.from_page_id \
                             AND from_page.workspace_id = ?5 \
                       ) \
                   ) \
               )",
            params![
                latest_page_id.as_bytes(),
                project_name,
                page.path.as_str(),
                workspace_name,
                page.workspace_id.as_bytes(),
            ],
        )?;
        // Legacy rows stored `[[_global:path]]` with `to_workspace` NULL and
        // were only refreshed when the source page lived in the default
        // workspace. The reserved home is always `default/_global`, so a
        // write of that page also heals NULL-workspace `_global` edges from
        // every workspace (issue #1042).
        if project_name == ai_memory_core::GLOBAL_SCOPE_PROJECT
            && workspace_name == ai_memory_core::DEFAULT_WORKSPACE_NAME
        {
            tx.execute(
                "UPDATE links \
                 SET to_page_id = ?1 \
                 WHERE to_project = ?2 AND to_path = ?3 AND to_workspace IS NULL",
                params![
                    latest_page_id.as_bytes(),
                    ai_memory_core::GLOBAL_SCOPE_PROJECT,
                    page.path.as_str(),
                ],
            )?;
        }
    }
    Ok(())
}

/// Begin (or re-affirm) a session row keyed on the caller-supplied id.
/// Idempotent: a second call with the same id leaves the row untouched.
pub fn begin_session(conn: &mut Connection, session: &NewSession) -> StoreResult<()> {
    begin_session_row(conn, session)
}

pub(crate) fn begin_session_in_transaction(
    tx: &Transaction<'_>,
    session: &NewSession,
) -> StoreResult<()> {
    begin_session_row(tx, session)?;
    let matches_receiver: bool = tx.query_row(
        "SELECT EXISTS( \
             SELECT 1 FROM sessions \
             WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3 \
               AND agent_kind = ?4 AND actor_user IS ?5 \
         )",
        params![
            session.id.as_bytes(),
            session.workspace_id.as_bytes(),
            session.project_id.as_bytes(),
            session.agent_kind.as_str(),
            session.actor_user.as_deref(),
        ],
        |row| row.get(0),
    )?;
    if !matches_receiver {
        return Err(StoreError::InvalidState(
            "startup receiver id belongs to a different scope, agent, or operator".into(),
        ));
    }
    Ok(())
}

/// Whether this session was purged and must not be recreated by late-arriving
/// events. Scoped: a purge in one project does not suppress ingest for a
/// session id in another.
fn session_is_purged(conn: &Connection, session: &NewSession) -> StoreResult<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS( \
             SELECT 1 FROM purged_sessions \
             WHERE session_id = ?1 AND workspace_id = ?2 AND project_id = ?3 \
         )",
        params![
            session.id.as_bytes(),
            session.workspace_id.as_bytes(),
            session.project_id.as_bytes(),
        ],
        |row| row.get::<_, i64>(0),
    )? == 1)
}

fn begin_session_row(conn: &Connection, session: &NewSession) -> StoreResult<()> {
    validate_identity_storage_key(session.actor_user.as_deref(), "session owner")?;
    // A purge must be terminal. The events that produced a session can still
    // be sitting undelivered in a client hook spool; without this check the
    // next drain recreates the session row and the observations land again,
    // silently undoing a deletion an application already promised its user
    // (#387). The other place a session row is created, hook admission in
    // `admit_hook_session_event`, repeats the guard.
    if session_is_purged(conn, session)? {
        return Err(StoreError::SessionPurged(session.id.to_string()));
    }
    let now = session
        .occurred_at
        .unwrap_or_else(|| Timestamp::now().as_microsecond());
    let agent = session.agent_kind.as_str();
    let cwd: Option<String> = session
        .cwd
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    // `begin_session` creates interactive and system sessions (MCP `begin`,
    // backfill, maintenance), which never carry a launcher origin, so this path
    // leaves `sessions.origin` at its NULL default (#2180). The hook ingest path
    // (`admit_hook_session_event`) is the only writer of a non-NULL origin.
    conn.execute(
        "INSERT INTO sessions \
         (id, workspace_id, project_id, agent_kind, cwd, started_at, actor_user) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
         ON CONFLICT(id) DO NOTHING",
        params![
            session.id.as_bytes(),
            session.workspace_id.as_bytes(),
            session.project_id.as_bytes(),
            agent,
            cwd,
            now,
            session.actor_user.as_deref(),
        ],
    )?;
    Ok(())
}

/// Stamp a session as ended, optionally linking the synthesised summary page,
/// and record the observation generation covered by this end.
pub fn end_session(
    conn: &mut Connection,
    session_id: &SessionId,
    summary_page_id: Option<&PageId>,
) -> StoreResult<()> {
    let tx = conn.transaction()?;
    end_session_row(&tx, session_id, summary_page_id, None)?;
    tx.commit()?;
    Ok(())
}

/// Atomically end a lifecycle-only session and return its startup handoff to
/// the open pool.
///
/// Only a handoff claimed by this exact receiver session is reopened. The
/// compare-and-set protects a baton that has moved to any other state, while
/// clearing all acceptance metadata makes a later claim indistinguishable
/// from the original open row.
pub fn end_lifecycle_only_session(
    conn: &mut Connection,
    session_id: &SessionId,
) -> StoreResult<LifecycleOnlyEndOutcome> {
    let tx = conn.transaction()?;
    let outcome = end_lifecycle_only_session_in_tx(&tx, session_id, None)?;
    tx.commit()?;
    Ok(outcome)
}

fn end_lifecycle_only_session_in_tx(
    tx: &Transaction<'_>,
    session_id: &SessionId,
    occurred_at: Option<i64>,
) -> StoreResult<LifecycleOnlyEndOutcome> {
    // Substantive is defined POSITIVELY: at least one observation that is
    // real work (a user prompt or a tool use). This MUST stay in sync with
    // `is_ephemeral_session` in ai-memory-hooks/src/router.rs — both sides
    // must classify every observation set identically, or this atomic
    // re-check would silently revert the router's verdict. Everything else,
    // including `stop` and `notification` (some harnesses, e.g. OpenCode,
    // fire these for purely internal work), is ephemeral.
    // The predicate text is shared with the reader's SessionEnd aggregates
    // (`SUBSTANTIVE_OBSERVATION_KIND_SQL`), so the two cannot drift.
    let has_substantive_observation: bool = tx.query_row(
        &format!(
            "SELECT EXISTS( \
                 SELECT 1 FROM observations \
                 WHERE session_id = ?1 AND {} \
             )",
            crate::reader::SUBSTANTIVE_OBSERVATION_KIND_SQL
        ),
        params![session_id.as_bytes()],
        |row| row.get(0),
    )?;
    if has_substantive_observation {
        return Ok(LifecycleOnlyEndOutcome::Substantive);
    }
    end_session_row(tx, session_id, None, occurred_at)?;
    let reopened: Option<(Vec<u8>, Vec<u8>, Vec<u8>)> = tx
        .query_row(
            "UPDATE handoffs \
             SET state = 'open', accepted_by = NULL, accepted_at = NULL, \
                 accepted_by_session = NULL, accepted_by_user = NULL \
             WHERE id = ( \
                 SELECT id FROM handoffs \
                 WHERE state = 'accepted' AND accepted_by_session = ?1 \
                 ORDER BY accepted_at DESC, created_at DESC LIMIT 1 \
             ) AND state = 'accepted' AND accepted_by_session = ?1 \
             RETURNING id, workspace_id, project_id",
            params![session_id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let reopened = reopened
        .map(|(id, workspace_id, project_id)| -> StoreResult<HandoffId> {
            let handoff_id = HandoffId::from_slice(&id)?;
            let workspace_id = WorkspaceId::from_slice(&workspace_id)?;
            let project_id = ProjectId::from_slice(&project_id)?;
            audit(
                tx,
                "release_lifecycle_only_handoff",
                Some(workspace_id.as_bytes()),
                Some(project_id.as_bytes()),
                None,
                None,
                Timestamp::now().as_microsecond(),
            )?;
            Ok(handoff_id)
        })
        .transpose()?;
    Ok(LifecycleOnlyEndOutcome::Ended {
        reopened_handoff: reopened,
    })
}

/// Delete the sweep-parked auto-improvement claim for one session, if the
/// sweep parked it.
///
/// The delete is filtered on the sweep's marker error, so a claim parked by
/// a genuine review failure (or any other claim state) is left intact. Runs
/// in the caller's transaction; both un-park sites — the real end and the
/// handoff reopen — must keep the session row and the claim consistent.
fn clear_abandoned_sweep_claim(conn: &Connection, session_id: &SessionId) -> StoreResult<()> {
    conn.execute(
        "DELETE FROM auto_improve_scheduler_claims \
         WHERE session_id = ?1 AND last_error = ?2",
        params![
            session_id.as_bytes(),
            crate::auto_improve::ABANDONED_SWEEP_CLAIM_ERROR
        ],
    )?;
    Ok(())
}

fn end_session_row(
    conn: &Connection,
    session_id: &SessionId,
    summary_page_id: Option<&PageId>,
    occurred_at: Option<i64>,
) -> StoreResult<()> {
    let now = occurred_at.unwrap_or_else(|| Timestamp::now().as_microsecond());
    let page_blob: Option<&[u8]> = summary_page_id.map(|p| &p.as_bytes()[..]);
    conn.execute(
        "UPDATE sessions \
         SET ended_at = ?1, summary_page_id = ?2, \
             ended_observation_count = (\
                 SELECT COUNT(*) FROM observations WHERE session_id = ?3\
             ) \
         WHERE id = ?3",
        params![now, page_blob, session_id.as_bytes()],
    )?;
    // A real end un-parks the claim the abandoned-session sweep left behind,
    // so a session that is resumed and then truly finished returns to the
    // auto-improvement queue. Only the sweep's marker is deleted.
    clear_abandoned_sweep_claim(conn, session_id)?;
    Ok(())
}

/// Close every session across every scope that has been open with no
/// activity since before `cutoff_us` (safety net).
///
/// This is the general case a `SessionStart`-triggered backfill never
/// reaches — a session that is never continued anywhere, in any scope, so
/// nothing ever asks the store about it again. It exists only to stop
/// `open_session_count` leaking forever; deliberately narrower than a
/// normal session end:
/// - No usage is attached (the server has no access to a client's
///   transcript file outside a live hook request).
/// - No consolidation is enqueued and `summary_page_id` stays `NULL` —
///   running LLM consolidation inside a blind time-based sweep against a
///   session that might still be slow-but-alive is a bigger risk than this
///   sweep should take (invariant #16). The observations remain durable and
///   reachable through the bounded raw-observation retrieval fallback.
///
/// One batched `UPDATE`, no per-scope iteration (invariant #2). Returns the
/// number of sessions closed.
///
/// In the same transaction the sweep parks an auto-improvement claim for
/// every session it closes (exhausted `attempts`, `last_error` marked with
/// [`crate::auto_improve::ABANDONED_SWEEP_CLAIM_ERROR`]): closing a session
/// is what makes it a candidate for the auto-improvement scheduler, and a
/// blind sweep must not queue an LLM review for a session it only guessed
/// was over. An existing claim — in flight, retryable or parked by a
/// genuine failure — is left untouched (`ON CONFLICT(session_id) DO
/// NOTHING`). A real `SessionEnd` with new observations un-parks the claim
/// in [`end_session_row`]; manual auto-improve stays available either way.
///
/// # Errors
/// Propagates any SQL error.
pub fn close_abandoned_sessions(conn: &mut Connection, cutoff_us: i64) -> StoreResult<u64> {
    let tx = conn.transaction()?;
    // The claims are inserted BEFORE the UPDATE, with the exact same
    // selection predicate: once the UPDATE has run the sessions no longer
    // match (`ended_at IS NULL` is gone), so they would no longer be
    // identifiable.
    let now = Timestamp::now().as_microsecond();
    tx.execute(
        "INSERT INTO auto_improve_scheduler_claims \
             (workspace_id, project_id, session_id, claimed_at, attempts, last_error, last_failed_at) \
         SELECT s.workspace_id, s.project_id, s.id, ?2, ?3, ?4, ?2 \
         FROM sessions s \
         WHERE s.ended_at IS NULL \
           AND COALESCE( \
                 (SELECT MAX(o.created_at) FROM observations o WHERE o.session_id = s.id), \
                 s.started_at) < ?1 \
         ON CONFLICT(session_id) DO NOTHING",
        params![
            cutoff_us,
            now,
            crate::auto_improve::AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS,
            crate::auto_improve::ABANDONED_SWEEP_CLAIM_ERROR,
        ],
    )?;
    let changed = tx.execute(
        "UPDATE sessions \
         SET ended_at = COALESCE( \
                 (SELECT MAX(o.created_at) FROM observations o WHERE o.session_id = sessions.id), \
                 started_at), \
             ended_observation_count = ( \
                 SELECT COUNT(*) FROM observations WHERE session_id = sessions.id \
             ) \
         WHERE ended_at IS NULL \
           AND COALESCE( \
                 (SELECT MAX(o.created_at) FROM observations o WHERE o.session_id = sessions.id), \
                 started_at) < ?1",
        params![cutoff_us],
    )?;
    tx.commit()?;
    Ok(u64::try_from(changed).unwrap_or(0))
}

/// Record a session's reported cumulative token usage (token-cost
/// visibility). The reported values are the harness's own running totals
/// for the whole session, not deltas, so the upsert keeps `MAX(existing,
/// reported)` per column: a replayed or out-of-order hook delivery can
/// therefore never lower a total. `model` only overwrites a stored value
/// when the new report actually names one, so a later report that could
/// not determine the model does not blank out an earlier one.
pub fn upsert_session_usage(conn: &Connection, usage: &NewSessionUsage) -> StoreResult<()> {
    let now = Timestamp::now().as_microsecond();
    conn.execute(
        "INSERT INTO session_usage \
             (session_id, input_tokens, output_tokens, cache_write_tokens, \
              cache_read_tokens, model, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
         ON CONFLICT(session_id) DO UPDATE SET \
             input_tokens = MAX(input_tokens, excluded.input_tokens), \
             output_tokens = MAX(output_tokens, excluded.output_tokens), \
             cache_write_tokens = MAX(cache_write_tokens, excluded.cache_write_tokens), \
             cache_read_tokens = MAX(cache_read_tokens, excluded.cache_read_tokens), \
             model = COALESCE(excluded.model, model), \
             updated_at = excluded.updated_at",
        params![
            usage.session_id.as_bytes(),
            i64::try_from(usage.input_tokens).unwrap_or(i64::MAX),
            i64::try_from(usage.output_tokens).unwrap_or(i64::MAX),
            i64::try_from(usage.cache_write_tokens).unwrap_or(i64::MAX),
            i64::try_from(usage.cache_read_tokens).unwrap_or(i64::MAX),
            usage.model,
            now,
        ],
    )?;
    Ok(())
}

/// Persist one bounded batch and its derived session totals in one transaction.
pub fn upsert_token_calls(
    conn: &mut Connection,
    session_id: SessionId,
    calls: &[ai_memory_core::TokenCall],
) -> StoreResult<()> {
    let tx = conn.transaction()?;
    let now = Timestamp::now().as_microsecond();
    for call in calls.iter().take(256) {
        let context = call.context.as_ref();
        let response_at = context
            .and_then(|c| c.recorded_at.as_deref())
            .and_then(|s| s.parse::<Timestamp>().ok())
            .map(|t| t.as_microsecond());
        tx.prepare_cached(
            "INSERT INTO token_calls \
                 (session_id, call_id, model, input_tokens, output_tokens, \
                  cache_write_tokens, cache_read_tokens, observed_at, turn_id, native_response_id, response_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
             ON CONFLICT(session_id, call_id) DO UPDATE SET \
                 model = COALESCE(excluded.model, model), \
                 input_tokens = MAX(input_tokens, excluded.input_tokens), \
                 output_tokens = MAX(output_tokens, excluded.output_tokens), \
                 cache_write_tokens = MAX(cache_write_tokens, excluded.cache_write_tokens), \
                 cache_read_tokens = MAX(cache_read_tokens, excluded.cache_read_tokens), \
                 turn_id = COALESCE(turn_id, excluded.turn_id), \
                 native_response_id = COALESCE(native_response_id, excluded.native_response_id), \
                 response_at = COALESCE(response_at, excluded.response_at)",
        )?
        .execute(params![
            session_id.as_bytes(),
            call.call_id,
            call.model,
            call.input_tokens.min(1_000_000_000) as i64,
            call.output_tokens.min(1_000_000_000) as i64,
            call.cache_write_tokens.min(1_000_000_000) as i64,
            call.cache_read_tokens.min(1_000_000_000) as i64,
            now,
            context.and_then(|c| c.turn_id.as_deref()),
            context.and_then(|c| c.response_id.as_deref()),
            response_at,
        ])?;
        if let Some(context) = context
            && !context.tools.is_empty()
        {
            let mut insert_tool = tx.prepare_cached(
                "INSERT INTO token_call_tools (session_id, call_id, tool_id, tool_name, relation, is_error) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(session_id, call_id, tool_id, relation) DO UPDATE SET \
                     tool_name = excluded.tool_name, \
                     is_error = CASE WHEN is_error = 1 OR excluded.is_error = 1 THEN 1 \
                                     ELSE COALESCE(excluded.is_error, is_error) END",
            )?;
            for tool in context.tools.iter().take(16) {
                insert_tool.execute(params![
                    session_id.as_bytes(),
                    call.call_id,
                    tool.id,
                    tool.name,
                    tool.relation.as_str(),
                    tool.is_error,
                ])?;
            }
        }
    }
    let usage = tx.query_row(
        "SELECT SUM(input_tokens), SUM(output_tokens), \
                SUM(cache_write_tokens), SUM(cache_read_tokens) \
         FROM token_calls WHERE session_id = ?1",
        params![session_id.as_bytes()],
        |r| {
            Ok(NewSessionUsage {
                session_id,
                input_tokens: r.get::<_, Option<u64>>(0)?.unwrap_or(0),
                output_tokens: r.get::<_, Option<u64>>(1)?.unwrap_or(0),
                cache_write_tokens: r.get::<_, Option<u64>>(2)?.unwrap_or(0),
                cache_read_tokens: r.get::<_, Option<u64>>(3)?.unwrap_or(0),
                model: calls.iter().take(256).find_map(|c| c.model.clone()),
            })
        },
    )?;
    upsert_session_usage(&tx, &usage)?;
    tx.commit()?;
    Ok(())
}

/// A candidate correction for one session's `started_at`/`ended_at`, as
/// computed by the CLI from the operator's local transcripts and posted to
/// `POST /admin/repair-session-times` (`ai-memory repair-backfill-timestamps`).
#[derive(Debug, Clone, Copy)]
pub struct SessionTimesCandidate {
    /// Session to repair.
    pub session_id: SessionId,
    /// Replacement `started_at`, Unix microseconds.
    pub started_at_us: i64,
    /// Replacement `ended_at`, or `None` to leave the column as it is.
    pub ended_at_us: Option<i64>,
}

/// Why one candidate produced no change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTimesSkipReason {
    /// No `sessions` row with this id belongs to the caller's
    /// `(workspace_id, project_id)` — either the id does not exist at all,
    /// or it belongs to a different scope. The two are never distinguished:
    /// like `purge_session`, scope containment must not leak whether an id
    /// exists elsewhere.
    NotFound,
    /// The row already sits at or before the candidate's own end (or start,
    /// when it carries no end): it does not carry the backfill bug's
    /// signature (`started_at` dated after the transcript actually ended),
    /// so it is left alone rather than rewritten on the caller's say-so.
    /// Makes a repeat run against an already-repaired or never-broken
    /// session (e.g. one the fixed `backfill` imported) a no-op.
    NotFlattened,
    /// The candidate already matches the stored row: nothing to write.
    Unchanged,
    /// `started_at_us`, or `ended_at_us` when given, is not a positive
    /// microsecond timestamp.
    InvalidTime,
    /// `ended_at_us` is given and is earlier than `started_at_us`, or
    /// `started_at_us` is later than the end the row will have once this
    /// candidate is applied (its own `ended_at_us`, or, when that is absent,
    /// the row's current `ended_at`).
    InvertedTimes,
    /// `started_at_us` or `ended_at_us` is more than five minutes past "now"
    /// — a repair never moves a session into the future.
    FutureTime,
}

/// Microsecond slack allowed past "now" before a candidate time is refused as
/// being in the future — clock-skew margin, not a real correction target.
const REPAIR_TIMES_FUTURE_SLACK_US: i64 = 5 * 60 * 1_000_000;

/// One session actually rewritten by [`repair_session_times`].
#[derive(Debug, Clone, Copy)]
pub struct RepairedSessionTimes {
    /// Session that was rewritten.
    pub session_id: SessionId,
    /// `started_at` before the repair.
    pub old_started_at_us: i64,
    /// `ended_at` before the repair.
    pub old_ended_at_us: Option<i64>,
    /// `started_at` after the repair.
    pub new_started_at_us: i64,
    /// `ended_at` after the repair (unchanged when `None`).
    pub new_ended_at_us: Option<i64>,
    /// The candidate carried an `ended_at_us`, but the session was open
    /// (`ended_at` was `NULL`) — `started_at` was still applied, `ended_at`
    /// was deliberately left `NULL`.
    pub end_kept_open: bool,
}

/// One candidate that changed nothing — whether because it never matched a
/// session in scope ([`SessionTimesSkipReason::NotFound`]) or because it did
/// match one but was refused or was a no-op.
#[derive(Debug, Clone, Copy)]
pub struct SkippedSessionTimes {
    /// Session the candidate named.
    pub session_id: SessionId,
    /// Why nothing was written for it.
    pub reason: SessionTimesSkipReason,
}

/// Outcome of one [`repair_session_times`] call.
#[derive(Debug, Clone, Default)]
pub struct RepairSessionTimesSummary {
    /// Sessions whose `started_at`/`ended_at` changed (or would change).
    pub repaired: Vec<RepairedSessionTimes>,
    /// Sessions that were not touched, with why.
    pub skipped: Vec<SkippedSessionTimes>,
}

/// Validate and, when `commit`, apply a batch of session-time corrections
/// scoped to `(workspace_id, project_id)`, in ONE transaction — the store
/// side of `POST /admin/repair-session-times`
/// (`ai-memory repair-backfill-timestamps`).
///
/// Every candidate is validated against the row this same transaction reads
/// for it, never against anything the caller already believed:
///
/// - A `session_id` that does not belong to this scope is
///   [`SessionTimesSkipReason::NotFound`] and left untouched (scope
///   containment, like `purge_session`'s).
/// - **The bug's own signature is the gate, not the caller's say-so.** A row
///   is only a candidate for repair when its current `started_at` sits after
///   the candidate's own end (or its own start, when the candidate carries no
///   end) — that is what "backfill imported this at the wrong, later, import
///   time" looks like. A row that already sits at or before that point is
///   [`SessionTimesSkipReason::NotFlattened`]: this endpoint is a targeted
///   bug repair, not a generic "set session times" primitive that would
///   happily rewrite a correctly hook-captured session's real times. This
///   also makes a re-run against an already-repaired session, or one a fixed
///   `backfill` imported in the first place, a true no-op.
/// - Nonsensical, inverted (see [`SessionTimesSkipReason::InvertedTimes`]),
///   or future-dated times are refused outright.
/// - A session whose `ended_at` is currently `NULL` (open) never has an end
///   time imposed on it, even when the candidate carries one — only
///   `started_at` is applied in that case, exactly like
///   [`RepairedSessionTimes::end_kept_open`] reports.
/// - A candidate that would not change anything is
///   [`SessionTimesSkipReason::Unchanged`] rather than counted as repaired.
///
/// `commit = false` performs the identical validation and writes, then rolls
/// the transaction back before returning — a dry run is the literal
/// would-be outcome, not a separate code path, same as [`move_session`]. A
/// single `audit_log` row (`op = "repair_session_times"`) is written for the
/// whole batch, with the repaired sessions' old/new times as `detail`; it
/// survives only when `commit` is true, same rollback.
///
/// # Errors
/// Propagates any SQL failure. Per-candidate scope/validation problems are
/// reported in the returned summary, never as an `Err`.
pub fn repair_session_times(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    candidates: &[SessionTimesCandidate],
    now_us: i64,
    author_id: Option<ai_memory_core::UserId>,
    commit: bool,
) -> StoreResult<RepairSessionTimesSummary> {
    let tx = conn.transaction()?;
    let mut summary = RepairSessionTimesSummary::default();

    for candidate in candidates {
        let sid = candidate.session_id.as_bytes();
        let row: Option<(i64, Option<i64>)> = tx
            .query_row(
                "SELECT started_at, ended_at FROM sessions \
                 WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3",
                params![&sid[..], workspace_id.as_bytes(), project_id.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((old_started_at_us, old_ended_at_us)) = row else {
            summary.skipped.push(SkippedSessionTimes {
                session_id: candidate.session_id,
                reason: SessionTimesSkipReason::NotFound,
            });
            continue;
        };

        // Candidate sanity first — a malformed candidate is refused as such
        // regardless of whether the row it names happens to look flattened.
        if candidate.started_at_us <= 0 || candidate.ended_at_us.is_some_and(|e| e <= 0) {
            summary.skipped.push(SkippedSessionTimes {
                session_id: candidate.session_id,
                reason: SessionTimesSkipReason::InvalidTime,
            });
            continue;
        }
        if candidate
            .ended_at_us
            .is_some_and(|ended| ended < candidate.started_at_us)
        {
            summary.skipped.push(SkippedSessionTimes {
                session_id: candidate.session_id,
                reason: SessionTimesSkipReason::InvertedTimes,
            });
            continue;
        }
        let future_cutoff = now_us + REPAIR_TIMES_FUTURE_SLACK_US;
        if candidate.started_at_us > future_cutoff
            || candidate.ended_at_us.is_some_and(|e| e > future_cutoff)
        {
            summary.skipped.push(SkippedSessionTimes {
                session_id: candidate.session_id,
                reason: SessionTimesSkipReason::FutureTime,
            });
            continue;
        }

        // Never impose an end time on a session the store still has open.
        let end_kept_open = old_ended_at_us.is_none() && candidate.ended_at_us.is_some();
        let new_ended_at_us = if old_ended_at_us.is_none() {
            None
        } else {
            candidate.ended_at_us
        };

        // A candidate that already matches the stored row exactly is a no-op
        // regardless of whether the row looks flattened — checked before that
        // judgement call so an exact repeat never needs it.
        if candidate.started_at_us == old_started_at_us
            && new_ended_at_us.is_none_or(|new_end| Some(new_end) == old_ended_at_us)
        {
            summary.skipped.push(SkippedSessionTimes {
                session_id: candidate.session_id,
                reason: SessionTimesSkipReason::Unchanged,
            });
            continue;
        }

        // The bug's signature: backfill dated the row at import time, which
        // is always AFTER the transcript's own last (or only) event. A row
        // already dated at or before that point is not the bug, whatever the
        // caller's candidate says — refuse to touch it. (Passing this check
        // implies `candidate.started_at_us < old_started_at_us`, so it can
        // never itself produce an `Unchanged` candidate — the check above is
        // not redundant with this one.)
        let candidate_end = candidate.ended_at_us.unwrap_or(candidate.started_at_us);
        if old_started_at_us <= candidate_end {
            summary.skipped.push(SkippedSessionTimes {
                session_id: candidate.session_id,
                reason: SessionTimesSkipReason::NotFlattened,
            });
            continue;
        }

        // The end the row will actually have once this candidate lands (its
        // own new end, or, when that stays NULL/unwritten, whatever end it
        // already had) must not be earlier than the new start — otherwise an
        // omitted `ended_at_us` on an already-closed session could still
        // invert the row.
        if let Some(effective_end) = new_ended_at_us.or(old_ended_at_us)
            && candidate.started_at_us > effective_end
        {
            summary.skipped.push(SkippedSessionTimes {
                session_id: candidate.session_id,
                reason: SessionTimesSkipReason::InvertedTimes,
            });
            continue;
        }

        tx.execute(
            "UPDATE sessions SET started_at = ?1, ended_at = COALESCE(?2, ended_at) \
             WHERE id = ?3 AND workspace_id = ?4 AND project_id = ?5",
            params![
                candidate.started_at_us,
                new_ended_at_us,
                &sid[..],
                workspace_id.as_bytes(),
                project_id.as_bytes(),
            ],
        )?;
        summary.repaired.push(RepairedSessionTimes {
            session_id: candidate.session_id,
            old_started_at_us,
            old_ended_at_us,
            new_started_at_us: candidate.started_at_us,
            new_ended_at_us,
            end_kept_open,
        });
    }

    if !summary.repaired.is_empty() {
        let detail = serde_json::json!({
            "sessions": summary
                .repaired
                .iter()
                .map(|r| serde_json::json!({
                    "session_id": r.session_id.to_string(),
                    "old_started_at_us": r.old_started_at_us,
                    "old_ended_at_us": r.old_ended_at_us,
                    "new_started_at_us": r.new_started_at_us,
                    "new_ended_at_us": r.new_ended_at_us,
                }))
                .collect::<Vec<_>>(),
        })
        .to_string();
        audit_with_detail(
            &tx,
            "repair_session_times",
            Some(workspace_id.as_bytes()),
            Some(project_id.as_bytes()),
            None,
            author_id.as_ref().map(ai_memory_core::UserId::as_bytes),
            now_us,
            &detail,
        )?;
    }

    if commit {
        tx.commit()?;
    } else {
        tx.rollback()?;
    }
    Ok(summary)
}

/// Append a single observation. Caller is expected to have already
/// inserted the parent session via [`begin_session`].
pub fn insert_observation(
    conn: &mut Connection,
    obs: &NewObservation,
) -> StoreResult<ObservationId> {
    insert_observation_row(conn, obs)
}

/// Ingest-keys older than this are swept opportunistically on every keyed
/// insert. Ordinary keys only need to outlive the client spool (7 days + retry
/// backoff); recovery keys remain tied to their stored session until it is purged.
pub(crate) const INGEST_KEY_TTL_MICROS: i64 = 30 * 24 * 60 * 60 * 1_000_000;

pub(crate) fn recovery_ingest_key(key: &str) -> bool {
    key.strip_prefix("recovery_").is_some_and(|digest| {
        digest.len() == 55 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn recovery_event_identity(obs: &NewObservation, agent: Option<&str>) -> String {
    let mut hasher = Sha256::new();
    let session_id = obs.session_id.to_string();
    for value in [
        Some(session_id.as_str()),
        agent,
        Some(obs.kind.as_str()),
        obs.extension.as_deref(),
        obs.source_event.as_deref(),
        Some(obs.title.as_str()),
        Some(obs.body.as_str()),
    ] {
        if let Some(value) = value {
            hasher.update(value.len().to_be_bytes());
            hasher.update(value.as_bytes());
        } else {
            hasher.update(usize::MAX.to_be_bytes());
        }
    }
    hasher.update(obs.occurred_at.unwrap_or_default().to_be_bytes());
    format!("{digest:x}", digest = hasher.finalize())
}

/// Claim a project-scoped ingest key and append its observation atomically.
///
/// The key claim and the observation row commit in ONE transaction: either
/// both land or neither does, so a crash cannot claim a key without its
/// observation. A claimed-but-incomplete key tells the ingest path to resume
/// downstream wiki/handoff effects without inserting another observation. A
/// completed key means the whole event can be acknowledged and skipped.
pub fn insert_observation_keyed(
    conn: &mut Connection,
    obs: &NewObservation,
    ingest_key: &str,
) -> StoreResult<IngestObservationOutcome> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;

    // Sweep before looking up the current key so an expired key can be reused
    // even when no unrelated keyed event arrived in the meantime.
    tx.execute(
        "DELETE FROM ingest_keys WHERE recovery_retained = 0 AND seen_at < ?1",
        params![now - INGEST_KEY_TTL_MICROS],
    )?;
    let recovery = recovery_ingest_key(ingest_key);
    let session_agent = if recovery {
        tx.query_row(
            "SELECT agent_kind FROM sessions WHERE id = ?1",
            params![obs.session_id.as_bytes()],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    } else {
        None
    };
    let event_identity = recovery.then(|| recovery_event_identity(obs, session_agent.as_deref()));
    type IngestKeyRow = (
        Option<i64>,
        Option<Vec<u8>>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    if recovery && session_agent.is_none() {
        return Err(StoreError::SessionCollision);
    }
    let existing: Option<IngestKeyRow> = tx
        .query_row(
            "SELECT completed_at, session_id, agent_kind, observation_kind, event_identity FROM ingest_keys \
             WHERE project_id = ?1 AND key = ?2",
            params![obs.project_id.as_bytes(), ingest_key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?;
    if let Some((completed_at, session_id, agent, kind, identity)) = existing {
        if recovery
            && (session_id.as_deref() != Some(obs.session_id.as_bytes())
                || agent.as_deref() != session_agent.as_deref()
                || kind.as_deref() != Some(obs.kind.as_str())
                || identity.as_deref() != event_identity.as_deref())
        {
            return Err(StoreError::SessionCollision);
        }
        tx.commit()?;
        return Ok(if completed_at.is_some() {
            IngestObservationOutcome::AlreadyComplete
        } else {
            IngestObservationOutcome::ResumePending
        });
    }

    tx.execute(
        "INSERT INTO ingest_keys (project_id, key, seen_at, completed_at, session_id, agent_kind, observation_kind, event_identity, recovery_retained) \
         VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8)",
        params![
            obs.project_id.as_bytes(),
            ingest_key,
            now,
            recovery.then_some(obs.session_id.as_bytes()),
            session_agent,
            recovery.then_some(obs.kind.as_str()),
            event_identity,
            i64::from(recovery)
        ],
    )?;
    let id = insert_observation_row(&tx, obs)?;
    tx.commit()?;
    Ok(IngestObservationOutcome::Inserted(id))
}

/// Find or create the hook session, validate its immutable tuple and owner,
/// optionally claim an ingest key, and append the observation in one writer
/// transaction. Validation always precedes key mutation.
///
/// `moved_from_cwd` marks an explicit native relocation (OpenCode
/// `session.moved`): when the stored cwd still matches it, the live session
/// row is rebound to this event's scope and cwd in the same transaction.
pub fn admit_hook_session_event(
    conn: &mut Connection,
    session: &NewSession,
    obs: &NewObservation,
    owner_filter: &OwnerFilter,
    ingest_key: Option<&str>,
    moved_from_cwd: Option<&str>,
    display_name: Option<&ai_memory_core::SessionDisplayName>,
) -> StoreResult<HookSessionAdmission> {
    if obs.session_id != session.id
        || obs.workspace_id != session.workspace_id
        || obs.project_id != session.project_id
    {
        return Err(StoreError::InvalidState(
            "hook observation does not match its session tuple".into(),
        ));
    }
    let session_end = obs.kind == ObservationKind::SessionEnd;
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    type Row = (
        Vec<u8>,
        Vec<u8>,
        String,
        Option<String>,
        Option<i64>,
        u64,
        Option<String>,
        Option<String>,
    );
    let existing: Option<Row> = tx.query_row(
        "SELECT workspace_id, project_id, agent_kind, actor_user, ended_at, ended_observation_count, cwd, origin FROM sessions WHERE id = ?1",
        params![session.id.as_bytes()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
    ).optional()?;
    let (owner, ended_at, ended_count, stored_cwd, scope) = match existing {
        Some((ws, project, agent, owner, ended_at, ended_count, cwd, stored_origin)) => {
            // Corrupt owners fail closed, including for Any recovery. Owner
            // and agent identify WHO the session belongs to, so a mismatch
            // there is a genuine UUID collision and is terminal. The owner is
            // checked first and stays opaque: only a caller the owner check
            // admitted learns which agent holds the session (#2023).
            if owner
                .as_deref()
                .is_some_and(|value| IdentityKey::from_storage_key(value).is_none())
                || !owner_filter.admits(owner.as_deref())
            {
                return Err(StoreError::SessionCollision);
            }
            if agent != session.agent_kind.as_str() {
                return Err(StoreError::SessionAgentMismatch {
                    bound: AgentKind::from_wire(&agent),
                });
            }
            // Scope is NOT identity. Under the default `follow-cwd` routing a
            // mid-session `cd` into another project legitimately resolves this
            // event to a different (workspace, project) than the session row,
            // and the observation belongs in the project it names — that is
            // exactly the record-splitting `[routing] mid_session = "sticky"`
            // exists to opt out of. Treating the difference as a collision
            // silently DROPPED those events instead of recording them.
            //
            // A terminal event is the exception: a session ends in the scope
            // it was recorded in. An end naming a different scope still ends
            // it when it comes from the session's own cwd — the scope drifted
            // under the same directory, e.g. a `.ai-memory.toml` appeared
            // mid-session. Otherwise it is not this session's end and is
            // dropped (the pre-guard `SessionEndDisposition::DropInvalid`
            // arm). Owner and agent were already checked above, so a foreign
            // operator or agent never gets this far.
            let scoped_to_session = ws.as_slice() == session.workspace_id.as_bytes()
                && project.as_slice() == session.project_id.as_bytes();
            let same_cwd = matches!(
                (cwd.as_deref(), session.cwd.as_deref()),
                (Some(stored), Some(event))
                    if crate::reader::normalize_cwd(stored)
                        == crate::reader::normalize_cwd(&event.to_string_lossy())
            );
            if session_end && !scoped_to_session && !same_cwd {
                tx.commit()?;
                return Ok(HookSessionAdmission::InvalidScopedEnd);
            }
            // A session row can be created by the handoff-accept path before
            // this automation-tagged capture event arrives (#2180). Stamp the
            // origin the first time an automation event meets a row that has
            // none, so the profile harvester's origin filter is reliable no
            // matter which path created the row. The `origin IS NULL` guard
            // bounds this to one effective write per session.
            if let Some(origin) = session.origin
                && stored_origin.is_none()
            {
                tx.execute(
                    "UPDATE sessions SET origin = ?2 WHERE id = ?1 AND origin IS NULL",
                    params![session.id.as_bytes(), origin.as_str()],
                )?;
            }
            let scope = if session_end {
                (
                    WorkspaceId::from_slice(&ws)?,
                    ProjectId::from_slice(&project)?,
                )
            } else {
                (session.workspace_id, session.project_id)
            };
            (owner, ended_at, ended_count, cwd, scope)
        }
        None if session_end => {
            tx.commit()?;
            return Ok(HookSessionAdmission::InvalidMissingEnd);
        }
        None => {
            validate_identity_storage_key(session.actor_user.as_deref(), "session owner")?;
            if !owner_filter.admits(session.actor_user.as_deref()) {
                return Err(StoreError::SessionCollision);
            }
            // Hook ingest creates its session row here rather than through
            // `begin_session_row`, so a purge must hold against it too: a
            // late delivery for a purged session would otherwise bring the
            // session back (#387).
            if session_is_purged(&tx, session)? {
                return Err(StoreError::SessionPurged(session.id.to_string()));
            }
            // `now` is also the ingest-key TTL clock above; started_at honors
            // the caller's original event time (backfill) and only falls
            // back to it when absent (live capture).
            let started_at = session.occurred_at.unwrap_or(now);
            tx.execute(
                "INSERT INTO sessions (id, workspace_id, project_id, agent_kind, cwd, started_at, actor_user, origin) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![session.id.as_bytes(), session.workspace_id.as_bytes(), session.project_id.as_bytes(), session.agent_kind.as_str(), session.cwd.as_ref().map(|p| p.to_string_lossy().into_owned()), started_at, session.actor_user.as_deref(), session.origin.map(|o| o.as_str())],
            )?;
            (
                session.actor_user.clone(),
                None,
                0,
                None,
                (session.workspace_id, session.project_id),
            )
        }
    };
    let (workspace_id, project_id) = scope;
    let rescoped;
    let obs = if (obs.workspace_id, obs.project_id) == scope {
        obs
    } else {
        rescoped = NewObservation {
            workspace_id,
            project_id,
            ..obs.clone()
        };
        &rescoped
    };
    let guard = AdmittedSession {
        session_id: session.id,
        workspace_id,
        project_id,
        agent_kind: session.agent_kind,
        owner,
    };
    if session_end
        && ended_at.is_some()
        && !crate::reader::session_has_substantive_work_after_watermark(
            &tx,
            session.id,
            ended_count,
        )?
    {
        tx.commit()?;
        return Ok(HookSessionAdmission::AlreadyEnded { session: guard });
    }
    let ingest = if let Some(key) = ingest_key {
        tx.execute(
            "DELETE FROM ingest_keys WHERE recovery_retained = 0 AND seen_at < ?1",
            params![now - INGEST_KEY_TTL_MICROS],
        )?;
        let recovery = recovery_ingest_key(key);
        let event_identity =
            recovery.then(|| recovery_event_identity(obs, Some(session.agent_kind.as_str())));
        type IngestKeyRow = (
            Option<i64>,
            Option<Vec<u8>>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let old: Option<IngestKeyRow> = tx
            .query_row(
                "SELECT completed_at, session_id, agent_kind, observation_kind, event_identity FROM ingest_keys WHERE project_id = ?1 AND key = ?2",
                params![obs.project_id.as_bytes(), key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        match old {
            Some((done, keyed_session, keyed_agent, keyed_kind, keyed_identity)) => {
                if recovery
                    && (keyed_session.as_deref() != Some(obs.session_id.as_bytes())
                        || keyed_agent.as_deref() != Some(session.agent_kind.as_str())
                        || keyed_kind.as_deref() != Some(obs.kind.as_str())
                        || keyed_identity.as_deref() != event_identity.as_deref())
                {
                    return Err(StoreError::SessionCollision);
                }
                if done.is_some() {
                    IngestObservationOutcome::AlreadyComplete
                } else {
                    IngestObservationOutcome::ResumePending
                }
            }
            None => {
                tx.execute(
                    "INSERT INTO ingest_keys (project_id, key, seen_at, completed_at, session_id, agent_kind, observation_kind, event_identity, recovery_retained) \
                     VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        obs.project_id.as_bytes(),
                        key,
                        now,
                        recovery.then_some(obs.session_id.as_bytes()),
                        recovery.then_some(session.agent_kind.as_str()),
                        recovery.then_some(obs.kind.as_str()),
                        event_identity,
                        i64::from(recovery)
                    ],
                )?;
                IngestObservationOutcome::Inserted(insert_observation_row(&tx, obs)?)
            }
        }
    } else {
        IngestObservationOutcome::Inserted(insert_observation_row(&tx, obs)?)
    };
    // Compare-and-set on the source cwd so a stale or out-of-order move never
    // rebinds a newer location. Only the first admission of a keyed move may
    // rebind: a redelivery (complete or resumed) already had its chance in the
    // transaction that claimed the key, and replaying it after A -> B -> A
    // would drag the session back. An unkeyed move cannot prove it is not
    // such a replay. Earlier observations keep their scope.
    if let (Some(from), Some(stored), Some(target)) =
        (moved_from_cwd, stored_cwd.as_deref(), session.cwd.as_ref())
        && ingest_key.is_some()
        && ended_at.is_none()
        && matches!(ingest, IngestObservationOutcome::Inserted(_))
        && crate::reader::normalize_cwd(stored) == crate::reader::normalize_cwd(from)
    {
        tx.execute(
            "UPDATE sessions SET workspace_id = ?1, project_id = ?2, cwd = ?3 WHERE id = ?4",
            params![
                session.workspace_id.as_bytes(),
                session.project_id.as_bytes(),
                target.to_string_lossy(),
                session.id.as_bytes()
            ],
        )?;
    }
    if let Some(label) = display_name
        && matches!(ingest, IngestObservationOutcome::Inserted(_))
    {
        // An observation can follow cwd into another project. Only the owning
        // scope may rename this row, even when a foreign observation is valid.
        tx.execute(
            "UPDATE sessions SET display_name = ?1, display_name_updated_ns = ?2 \
             WHERE id = ?3 AND workspace_id = ?4 AND project_id = ?5 \
             AND (display_name_updated_ns IS NULL OR display_name_updated_ns < ?2)",
            params![
                label.name,
                label.updated_ns,
                session.id.as_bytes(),
                session.workspace_id.as_bytes(),
                session.project_id.as_bytes()
            ],
        )?;
    }
    tx.commit()?;
    if !session_end {
        Ok(HookSessionAdmission::Observation {
            session: guard,
            ingest,
        })
    } else if ended_at.is_some() {
        Ok(HookSessionAdmission::ReEnd {
            session: guard,
            ingest,
        })
    } else {
        Ok(HookSessionAdmission::EndOpen {
            session: guard,
            ingest,
        })
    }
}

fn validate_admitted_session(tx: &Transaction<'_>, admitted: &AdmittedSession) -> StoreResult<()> {
    let owner: Option<String> = tx.query_row(
        "SELECT actor_user FROM sessions WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3 AND agent_kind = ?4",
        params![admitted.session_id.as_bytes(), admitted.workspace_id.as_bytes(), admitted.project_id.as_bytes(), admitted.agent_kind.as_str()],
        |r| r.get(0),
    ).optional()?.ok_or(StoreError::SessionCollision)?;
    if owner != admitted.owner
        || owner
            .as_deref()
            .is_some_and(|v| IdentityKey::from_storage_key(v).is_none())
    {
        return Err(StoreError::SessionCollision);
    }
    Ok(())
}

/// Guarded hook equivalent of [`end_session`].
pub fn end_admitted_session(
    conn: &mut Connection,
    admitted: &AdmittedSession,
    page: Option<&PageId>,
    occurred_at: Option<i64>,
) -> StoreResult<()> {
    let tx = conn.transaction()?;
    validate_admitted_session(&tx, admitted)?;
    end_session_row(&tx, &admitted.session_id, page, occurred_at)?;
    tx.commit()?;
    Ok(())
}

/// Guarded hook lifecycle-only end.
pub fn end_admitted_lifecycle_only_session(
    conn: &mut Connection,
    admitted: &AdmittedSession,
    occurred_at: Option<i64>,
) -> StoreResult<LifecycleOnlyEndOutcome> {
    let tx = conn.transaction()?;
    validate_admitted_session(&tx, admitted)?;
    let outcome = end_lifecycle_only_session_in_tx(&tx, &admitted.session_id, occurred_at)?;
    tx.commit()?;
    Ok(outcome)
}

/// Guarded hook end plus automatic handoff in one transaction.
///
/// Returns `None` when the session still has an open explicit handoff of its
/// own ([`session_has_open_manual_handoff`]): the session ends, and no
/// template baton is left to linger next to the one the agent wrote (#2012).
pub fn end_admitted_session_with_handoff(
    conn: &mut Connection,
    admitted: &AdmittedSession,
    page: Option<&PageId>,
    handoff: &NewHandoff,
    occurred_at: Option<i64>,
) -> StoreResult<Option<HandoffId>> {
    if handoff.from_session_id != Some(admitted.session_id)
        || handoff.workspace_id != admitted.workspace_id
        || handoff.project_id != admitted.project_id
        || handoff.owner_user != admitted.owner
    {
        return Err(StoreError::SessionCollision);
    }
    let tx = conn.transaction()?;
    validate_admitted_session(&tx, admitted)?;
    end_session_row(&tx, &admitted.session_id, page, occurred_at)?;
    let id = if session_has_open_manual_handoff(&tx, handoff)? {
        None
    } else {
        Some(insert_handoff_row(&tx, handoff, false)?)
    };
    tx.commit()?;
    Ok(id)
}

/// Whether the automatic baton's source session already left an explicit
/// `memory_handoff_begin` handoff that nobody has claimed yet.
///
/// The explicit one is what the agent wrote on purpose while wrapping up, and
/// it wins delivery over any automatic baton, so a template baton written
/// beside it would only be offered later as a stale pending handoff. Once the
/// explicit one is claimed or cancelled, later automatic batons of the session
/// carry work newer than it and are written again.
fn session_has_open_manual_handoff(tx: &Transaction<'_>, h: &NewHandoff) -> StoreResult<bool> {
    let Some(session_id) = h.from_session_id.as_ref() else {
        return Ok(false);
    };
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM handoffs \
             WHERE from_session_id = ?1 AND workspace_id = ?2 AND project_id = ?3 \
               AND manual = 1 AND state = 'open')",
        params![
            session_id.as_bytes(),
            h.workspace_id.as_bytes(),
            h.project_id.as_bytes()
        ],
        |row| row.get(0),
    )?)
}

/// An idle auto-end candidate as selected by the server-side tick
/// ([`crate::reader::ReaderPool::idle_open_sessions`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdleEndAction {
    /// A substantive session: end it with its summary page and, when the
    /// caller asks for it, its consolidation job.
    Substantive {
        /// The latest `sessions/<id>.md` version the tick WROTE OR KEPT.
        /// The stamp re-verifies it is still the latest: a checkpoint or a
        /// real `SessionEnd` page landing after the tick's write would
        /// otherwise leave the stamp pointing at a page that no longer
        /// represents the session's work.
        expected_page_id: PageId,
        /// The session's observation count at the moment the digest was
        /// built (read in the digest's own snapshot: EVERY observation of
        /// the session, whatever project each row landed in — the same
        /// population `session_observation_count` counts). The stamp
        /// re-verifies the live count still equals it: a non-end observation
        /// landing after the digest would otherwise reach the watermark
        /// without reaching the page.
        observation_count: i64,
        /// The tick's clock, in Unix microseconds. `ended_at` is stamped
        /// with it — not with the session's last activity — so the
        /// auto-improvement discovery, which is ordered by `ended_at`, finds
        /// auto-ended sessions in the order they were ended.
        now_us: i64,
        /// Last activity at selection, in Unix microseconds. Reject newer
        /// observations even if they already made it into the digest.
        /// Also recorded in the audit detail next to the tick's clock.
        last_activity_us: i64,
    },
    /// A boundary-only session: end it without a page or a consolidation
    /// job; a handoff accepted for it reopens for its owner.
    LifecycleOnly {
        /// The tick's clock, as in [`Self::Substantive::now_us`].
        now_us: i64,
        /// The session's last activity, as in
        /// [`Self::Substantive::last_activity_us`].
        last_activity_us: i64,
    },
}

/// Outcome of one candidate in a batched idle end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleEndResult {
    /// The substantive session ended with its summary page and watermark.
    EndedSubstantive,
    /// The lifecycle-only session ended (releasing its accepted handoff
    /// when one existed).
    EndedLifecycleOnly,
    /// The session could no longer be ended: a real `SessionEnd` won the
    /// race (the CAS saw `ended_at` set), the candidate no longer matches
    /// its row's scope, the session resumed after selection, the
    /// observation count or the latest page version
    /// moved after the tick read it, or substantive work arrived before the
    /// lifecycle-only atomic re-check. The row is untouched.
    Lost,
}

/// One session for [`idle_end_sessions`], fully scoped so the guarded write
/// never trusts a caller-provided id alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleEndCandidate {
    /// Session to end.
    pub session_id: SessionId,
    /// Workspace the session row must belong to.
    pub workspace_id: WorkspaceId,
    /// Project the session row must belong to.
    pub project_id: ProjectId,
    /// Harness recorded on the session row.
    pub agent_kind: AgentKind,
    /// What the end does.
    pub action: IdleEndAction,
}

/// End a batch of idle sessions in one writer command.
///
/// Each candidate is stamped by its own guarded write. The substantive end
/// is an `UPDATE … WHERE ended_at IS NULL` CAS that ALSO re-verifies what the
/// summary page saw: the session's observation count (every row of the
/// session, whatever project each landed in) must still equal the
/// count read in the digest's snapshot, and the latest page version must still
/// be the one the tick wrote or kept. Any mismatch — a non-end observation,
/// a checkpoint page, or a real `SessionEnd` landing after the tick's read —
/// reports [`IdleEndResult::Lost`] and rolls the candidate's transaction
/// back: no stamp, no audit, no enqueue; the page the tick wrote stays an
/// ordinary version. The lifecycle-only end applies the same scope/open
/// guards before any mutation and re-checks substantiveness atomically,
/// reporting `Lost` instead of downgrading substantive work to a boundary-
/// only end. Immediately before the batch, the writer actor also snapshots
/// active managed-run session links. Since every managed-run link and idle
/// stamp is serialized through that actor, no link can land between this
/// decisive snapshot and the guarded writes.
///
/// `ended_at` is the tick's clock (`now_us`), and
/// `ended_observation_count` is counted in the same transaction as the
/// stamp, so a later real `SessionEnd` is `AlreadyEnded` (no new
/// observations) or `ReEnd` (new work arrived) against that watermark —
/// never a double end of the same work. The session's last activity is
/// preserved in the audit detail (`last_activity_us`). No handoff is
/// created here: the baton is the hook path's decision.
///
/// `enqueue_consolidation` is the server's resolved
/// `consolidate_on_session_end` flag, the same effect the hook path applies
/// to a substantive end, computed once per tick. The enqueue runs INSIDE the
/// stamp's transaction: a failed enqueue rolls back the stamp and the audit,
/// leaving the session open for the next tick. A lost candidate is never
/// enqueued.
///
/// # Errors
/// Returns a [`StoreError`] on any SQL or commit failure. A CAS miss is not
/// an error: it is reported per candidate as [`IdleEndResult::Lost`].
pub fn idle_end_sessions(
    conn: &mut Connection,
    candidates: &[IdleEndCandidate],
    enqueue_consolidation: bool,
) -> StoreResult<Vec<IdleEndResult>> {
    idle_end_sessions_inner(conn, candidates, enqueue_consolidation, None)
}

/// Test-only: [`idle_end_sessions`] with a `pre_stamp` hook that runs on
/// the writer connection BEFORE each candidate's stamp transaction opens
/// (after the previous candidate finished, before the `transaction()`
/// below) — not inside it. Lets a test race a real effect (a non-end
/// observation, a checkpoint page, a real `SessionEnd` stamp)
/// deterministically into the window between the tick's page write and the
/// stamp, without sleeps. The hook simulates a concurrent writer's effect
/// landing in that window; it is not a participant in the stamp
/// transaction.
#[cfg(test)]
pub fn idle_end_sessions_pre_stamp(
    conn: &mut Connection,
    candidates: &[IdleEndCandidate],
    enqueue_consolidation: bool,
    pre_stamp: &mut dyn FnMut(&mut Connection),
) -> StoreResult<Vec<IdleEndResult>> {
    idle_end_sessions_inner(conn, candidates, enqueue_consolidation, Some(pre_stamp))
}

fn idle_end_sessions_inner(
    conn: &mut Connection,
    candidates: &[IdleEndCandidate],
    enqueue_consolidation: bool,
    mut pre_stamp: Option<&mut dyn FnMut(&mut Connection)>,
) -> StoreResult<Vec<IdleEndResult>> {
    let mut results = Vec::with_capacity(candidates.len());
    // The production command holds the sole writer actor for the entire
    // batch, so one snapshot is decisive and avoids one query per candidate.
    // The test seam deliberately mutates between candidates and therefore
    // refreshes after each injected effect.
    let active_sessions = if pre_stamp.is_none() {
        Some(active_managed_run_sessions(conn)?)
    } else {
        None
    };
    for candidate in candidates {
        if let Some(hook) = pre_stamp.as_mut() {
            hook(conn);
        }
        let managed_run_active = match &active_sessions {
            Some(active) => active.contains(&candidate.session_id),
            None => active_managed_run_sessions(conn)?.contains(&candidate.session_id),
        };
        if managed_run_active {
            results.push(IdleEndResult::Lost);
            continue;
        }
        let result = match &candidate.action {
            IdleEndAction::Substantive {
                expected_page_id,
                observation_count,
                now_us,
                last_activity_us,
            } => {
                let tx = conn.transaction()?;
                let page_blob: &[u8] = expected_page_id.as_bytes();
                let changed = tx.execute(
                    "UPDATE sessions \
                     SET ended_at = ?1, summary_page_id = ?2, \
                         ended_observation_count = ( \
                             SELECT COUNT(*) FROM observations \
                             WHERE session_id = ?3 \
                         ) \
                     WHERE id = ?3 AND workspace_id = ?4 AND project_id = ?5 \
                       AND ended_at IS NULL \
                       AND NOT EXISTS ( \
                             SELECT 1 FROM observations \
                             WHERE session_id = ?3 AND created_at > ?8 \
                         ) \
                       AND ( \
                             SELECT COUNT(*) FROM observations \
                             WHERE session_id = ?3 \
                         ) = ?6 \
                       AND ( \
                             SELECT id FROM pages \
                             WHERE workspace_id = ?4 AND project_id = ?5 \
                               AND path = ?7 AND is_latest = 1 \
                         ) = ?2",
                    params![
                        *now_us,
                        page_blob,
                        candidate.session_id.as_bytes(),
                        candidate.workspace_id.as_bytes(),
                        candidate.project_id.as_bytes(),
                        *observation_count,
                        format!("sessions/{}.md", candidate.session_id),
                        *last_activity_us
                    ],
                )?;
                if changed == 0 {
                    // A real SessionEnd (or another writer) ended the
                    // session after the tick selected it, the session's
                    // work or its page moved after the tick's read, or the
                    // candidate no longer matches its row: the newer effect
                    // owns the row. Drop the transaction to roll back.
                    results.push(IdleEndResult::Lost);
                    continue;
                }
                audit_with_detail(
                    &tx,
                    "idle_session_end",
                    Some(candidate.workspace_id.as_bytes()),
                    Some(candidate.project_id.as_bytes()),
                    Some(expected_page_id.as_bytes()),
                    None,
                    *now_us,
                    &serde_json::json!({
                        "session_id": candidate.session_id.to_string(),
                        "action": "substantive",
                        "last_activity_us": *last_activity_us,
                    })
                    .to_string(),
                )?;
                // The enqueue runs inside the stamp's transaction: a failed
                // enqueue propagates, the transaction rolls back, and the
                // session stays open for the next tick.
                if enqueue_consolidation {
                    crate::session_consolidation::enqueue_in_tx(
                        &tx,
                        candidate.workspace_id,
                        candidate.project_id,
                        candidate.session_id,
                    )?;
                }
                tx.commit()?;
                IdleEndResult::EndedSubstantive
            }
            IdleEndAction::LifecycleOnly {
                now_us,
                last_activity_us,
            } => {
                let tx = conn.transaction()?;
                // The same guards as the substantive arm, before any
                // mutation or handoff release: the candidate's scope must
                // match the row and it must still be open and idle. Anything
                // else is a stale or foreign candidate: `Lost`, nothing
                // written.
                let open: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM sessions \
                     WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3 \
                       AND ended_at IS NULL \
                       AND NOT EXISTS ( \
                             SELECT 1 FROM observations \
                             WHERE session_id = ?1 AND created_at > ?4 \
                         )",
                    params![
                        candidate.session_id.as_bytes(),
                        candidate.workspace_id.as_bytes(),
                        candidate.project_id.as_bytes(),
                        *last_activity_us
                    ],
                    |row| row.get(0),
                )?;
                if open == 0 {
                    results.push(IdleEndResult::Lost);
                    continue;
                }
                let outcome =
                    end_lifecycle_only_session_in_tx(&tx, &candidate.session_id, Some(*now_us))?;
                match outcome {
                    LifecycleOnlyEndOutcome::Ended { .. } => {
                        // The auto-end audit is its own row in the stamp's
                        // transaction, distinct from the
                        // `release_lifecycle_only_handoff` row the handoff
                        // release writes when a handoff was released.
                        audit_with_detail(
                            &tx,
                            "idle_session_end",
                            Some(candidate.workspace_id.as_bytes()),
                            Some(candidate.project_id.as_bytes()),
                            None,
                            None,
                            *now_us,
                            &serde_json::json!({
                                "session_id": candidate.session_id.to_string(),
                                "action": "lifecycle_only",
                                "last_activity_us": *last_activity_us,
                            })
                            .to_string(),
                        )?;
                        tx.commit()?;
                        IdleEndResult::EndedLifecycleOnly
                    }
                    // Substantive work raced the tick's classification: leave
                    // the session open (the transaction rolls back) and let
                    // the real end — or the next tick — handle it.
                    LifecycleOnlyEndOutcome::Substantive => {
                        results.push(IdleEndResult::Lost);
                        continue;
                    }
                }
            }
        };
        results.push(result);
    }
    Ok(results)
}

fn active_managed_run_sessions(conn: &Connection) -> StoreResult<HashSet<SessionId>> {
    let mut stmt = conn.prepare(
        "SELECT native_session_id FROM managed_runs \
         WHERE state = 'active' AND native_session_id IS NOT NULL",
    )?;
    let mut rows = stmt.query([])?;
    let mut sessions = HashSet::new();
    while let Some(row) = rows.next()? {
        let native_session_id: String = row.get(0)?;
        sessions.insert(SessionId::from_native(&native_session_id));
    }
    Ok(sessions)
}

/// Mark a keyed hook event complete after its downstream effects finish.
///
/// This transition is idempotent so two resumed processors can converge on the
/// same completed key without turning a successful delivery into an error.
pub fn complete_observation_ingest(
    conn: &mut Connection,
    project_id: &ProjectId,
    ingest_key: &str,
) -> StoreResult<()> {
    if !complete_observation_ingest_if_claimed(conn, project_id, ingest_key)? {
        return Err(StoreError::InvalidState(
            "cannot complete an ingest key that was not claimed".into(),
        ));
    }
    Ok(())
}

/// Mark a keyed hook event complete when its observation claim exists.
///
/// Recovery paths use the boolean result to distinguish a pending native-hook
/// replay from an unkeyed or unrelated duplicate SessionEnd.
pub fn complete_observation_ingest_if_claimed(
    conn: &mut Connection,
    project_id: &ProjectId,
    ingest_key: &str,
) -> StoreResult<bool> {
    let completed_at = Timestamp::now().as_microsecond();
    let matched = conn.execute(
        "UPDATE ingest_keys \
         SET completed_at = COALESCE(completed_at, ?1) \
         WHERE project_id = ?2 AND key = ?3",
        params![completed_at, project_id.as_bytes(), ingest_key],
    )?;
    Ok(matched != 0)
}

/// The observation INSERT itself, shared by the plain and keyed paths
/// (`&Connection` so it also runs inside a [`rusqlite::Transaction`]).
fn insert_observation_row(conn: &Connection, obs: &NewObservation) -> StoreResult<ObservationId> {
    let id = ObservationId::new();
    let now = obs
        .occurred_at
        .unwrap_or_else(|| Timestamp::now().as_microsecond());
    let kind = observation_kind_as_str(obs.kind);
    let importance: i64 = i64::from(obs.importance.clamp(1, 10));
    let (extension, source_event) = match (&obs.extension, &obs.source_event) {
        (Some(extension), Some(source_event)) => {
            (Some(extension.as_str()), Some(source_event.as_str()))
        }
        _ => (None, None),
    };
    let trust_class = obs.effective_trust_class().as_str();
    let result = if has_trust_class_column(conn, "observations") {
        conn.execute(
            "INSERT INTO observations \
             (id, session_id, workspace_id, project_id, kind, extension, source_event, title, body, \
              importance, created_at, file_path, trust_class) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                id.as_bytes(),
                obs.session_id.as_bytes(),
                obs.workspace_id.as_bytes(),
                obs.project_id.as_bytes(),
                kind,
                extension,
                source_event,
                obs.title,
                obs.body,
                importance,
                now,
                obs.file_path,
                trust_class,
            ],
        )
    } else {
        conn.execute(
            "INSERT INTO observations \
             (id, session_id, workspace_id, project_id, kind, extension, source_event, title, body, \
              importance, created_at, file_path) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                id.as_bytes(),
                obs.session_id.as_bytes(),
                obs.workspace_id.as_bytes(),
                obs.project_id.as_bytes(),
                kind,
                extension,
                source_event,
                obs.title,
                obs.body,
                importance,
                now,
                obs.file_path,
            ],
        )
    };
    // Historical migration tests stop before V99 and exercise this helper
    // against that frozen schema, as with `finish_cjk_index_write`. A real
    // Store migrates first, so a missing column stays a fatal error in every
    // production build.
    #[cfg(test)]
    let result = match result {
        Err(error)
            if obs.file_path.is_none()
                && error.to_string().contains("no column named file_path") =>
        {
            conn.execute(
                "INSERT INTO observations \
                 (id, session_id, workspace_id, project_id, kind, extension, source_event, \
                  title, body, importance, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    id.as_bytes(),
                    obs.session_id.as_bytes(),
                    obs.workspace_id.as_bytes(),
                    obs.project_id.as_bytes(),
                    kind,
                    extension,
                    source_event,
                    obs.title,
                    obs.body,
                    importance,
                    now,
                ],
            )
        }
        other => other,
    };
    result?;
    index_observation_cjk(conn, conn.last_insert_rowid(), &obs.title, &obs.body)?;
    Ok(id)
}

/// Store / replace one page's embedding. Bytes are the host-endian
/// `f32` packing of the unit-normalised vector. Provider/model/dim
/// are denormalised onto the row so a single SELECT can detect
/// heterogeneity (refuse-on-mismatch path).
/// Why an embed attempt produced no embedding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedOutcome {
    /// The embedding provider returned an error.
    Failed,
    /// The page could not be read from the wiki.
    Unreadable,
    /// The page body was empty after trimming, so there was nothing to embed.
    /// Not an error, but permanent until the body changes — and previously
    /// indistinguishable from an idle pass.
    SkippedEmpty,
}

impl EmbedOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Unreadable => "unreadable",
            Self::SkippedEmpty => "skipped_empty",
        }
    }
}

/// Longest `detail` we keep. A provider error can carry a whole response body;
/// the ledger exists to say what happened, not to archive it.
const EMBED_FAILURE_DETAIL_MAX: usize = 500;

/// Record that an embed attempt on `page_id` did not produce an embedding.
///
/// Failure-only by design: a success writes nothing, because the existence of
/// a `page_embeddings` row already records it. That keeps the common path free
/// of an extra write and means a global `embed --force` cannot erase the
/// history here — it never touches this table (#528).
///
/// Upserts on `page_id`, so the row is always the most recent unsuccessful
/// attempt. It is deliberately left in place after a later pass succeeds: join
/// against `page_embeddings` to tell "still unresolved" from "recovered".
///
/// # Errors
/// Propagates SQL errors.
pub fn record_embed_failure(
    conn: &Connection,
    page_id: &PageId,
    outcome: EmbedOutcome,
    detail: Option<&str>,
) -> StoreResult<()> {
    let detail = detail.map(|d| {
        let mut truncated: String = d.chars().take(EMBED_FAILURE_DETAIL_MAX).collect();
        if truncated.chars().count() < d.chars().count() {
            truncated.push('…');
        }
        truncated
    });
    conn.execute(
        "INSERT INTO page_embed_failures (page_id, at, outcome, detail) \
         VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT(page_id) DO UPDATE SET \
             at = excluded.at, outcome = excluded.outcome, detail = excluded.detail",
        params![
            page_id.as_bytes(),
            Timestamp::now().as_microsecond(),
            outcome.as_str(),
            detail,
        ],
    )?;
    Ok(())
}

pub fn store_embedding(
    conn: &mut Connection,
    page_id: &PageId,
    vector_bytes: &[u8],
    provider: &str,
    model: &str,
    dim: u32,
) -> StoreResult<()> {
    let now = Timestamp::now().as_microsecond();
    conn.execute(
        "INSERT INTO page_embeddings (page_id, vector, provider, model, dim, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT(page_id) DO UPDATE SET \
             vector = excluded.vector, \
             provider = excluded.provider, \
             model = excluded.model, \
             dim = excluded.dim, \
             created_at = excluded.created_at",
        params![page_id.as_bytes(), vector_bytes, provider, model, dim, now,],
    )?;
    Ok(())
}

/// Store / replace a batch of page embeddings in one transaction.
pub fn store_embeddings(conn: &mut Connection, embeddings: &[EmbeddingWrite]) -> StoreResult<()> {
    store_embeddings_in_table(conn, "page_embeddings", embeddings)
}

/// Store / replace a batch of L0 abstract embeddings
/// (`page_abstract_embeddings`) in one transaction. Same row shape and
/// upsert rule as [`store_embeddings`]; only the table differs.
pub fn store_abstract_embeddings(
    conn: &mut Connection,
    embeddings: &[EmbeddingWrite],
) -> StoreResult<()> {
    store_embeddings_in_table(conn, "page_abstract_embeddings", embeddings)
}

fn store_embeddings_in_table(
    conn: &mut Connection,
    table: &'static str,
    embeddings: &[EmbeddingWrite],
) -> StoreResult<()> {
    if embeddings.is_empty() {
        return Ok(());
    }
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    {
        let sql = format!(
            "INSERT INTO {table} (page_id, vector, provider, model, dim, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(page_id) DO UPDATE SET \
                 vector = excluded.vector, \
                 provider = excluded.provider, \
                 model = excluded.model, \
                 dim = excluded.dim, \
                 created_at = excluded.created_at"
        );
        let mut stmt = tx.prepare(&sql)?;
        for embedding in embeddings {
            stmt.execute(params![
                embedding.page_id.as_bytes(),
                embedding.vector_bytes.as_slice(),
                embedding.provider.as_str(),
                embedding.model.as_str(),
                embedding.dim,
                now,
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Remove a page's L0 abstract embedding row, if any. Called when a page is
/// rewritten without its frontmatter `abstract:` so the abstract stream
/// never ranks on a line the page no longer carries.
pub fn delete_abstract_embedding(conn: &mut Connection, page_id: &PageId) -> StoreResult<()> {
    conn.execute(
        "DELETE FROM page_abstract_embeddings WHERE page_id = ?1",
        params![page_id.as_bytes()],
    )?;
    Ok(())
}

/// Fold per-client MCP tool-call deltas into their `(client, day)`
/// buckets. UPSERT per bucket inside one transaction: the buffer layer
/// in the MCP server coalesces a minute of calls into a handful of
/// entries, so this stays a few tiny rows per flush regardless of
/// traffic.
pub(crate) fn bump_client_activity(
    conn: &mut Connection,
    entries: &[(String, i64, u32, u32)],
) -> StoreResult<()> {
    if entries.is_empty() {
        return Ok(());
    }
    for (client, _, _, _) in entries {
        if !is_normalized_client_activity_label(client) {
            return Err(StoreError::InvalidState(
                "client activity label is not normalized".into(),
            ));
        }
    }
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO client_activity (client, day, reads, writes) \
             VALUES ( \
                 CASE \
                     WHEN ?1 = ?5 \
                       OR EXISTS ( \
                           SELECT 1 FROM client_activity \
                           WHERE client = ?1 AND day = ?2 \
                       ) \
                       OR ( \
                           SELECT COUNT(*) FROM client_activity \
                           WHERE day = ?2 AND client <> ?5 \
                       ) < ?6 \
                     THEN ?1 \
                     ELSE ?5 \
                 END, \
                 ?2, ?3, ?4 \
             ) \
             ON CONFLICT(client, day) DO UPDATE SET \
                 reads = CASE \
                     WHEN reads > 9223372036854775807 - excluded.reads \
                     THEN 9223372036854775807 \
                     ELSE reads + excluded.reads \
                 END, \
                 writes = CASE \
                     WHEN writes > 9223372036854775807 - excluded.writes \
                     THEN 9223372036854775807 \
                     ELSE writes + excluded.writes \
                 END",
        )?;
        for (client, day, reads, writes) in entries {
            if *reads == 0 && *writes == 0 {
                continue;
            }
            stmt.execute(params![
                client,
                day,
                reads,
                writes,
                crate::CLIENT_ACTIVITY_OVERFLOW_CLIENT,
                crate::CLIENT_ACTIVITY_MAX_CLIENTS_PER_DAY,
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn is_normalized_client_activity_label(client: &str) -> bool {
    if client.is_empty()
        || client != client.trim()
        || client.chars().count() > crate::CLIENT_ACTIVITY_MAX_NAME_CHARS
        || client.chars().any(|c| c.is_control() || is_bidi_control(c))
    {
        return false;
    }

    let mut previous_space = false;
    for c in client.chars() {
        if c.is_whitespace() {
            if c != ' ' || previous_space {
                return false;
            }
            previous_space = true;
        } else {
            previous_space = false;
        }
    }
    true
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
    )
}

/// Bump `access_count` + `last_accessed_at` for the pages whose ids
/// appear in `page_ids`. Idempotent for unknown ids (no-op).
/// Used by the read path to feed the M8 reinforcement term.
///
/// Bump shared access counters and record an optional typed operator as a
/// distinct reader. Both mutations commit in the same transaction.
pub fn bump_access_for_pages_for_actor(
    conn: &mut Connection,
    page_ids: &[PageId],
    actor: Option<&IdentityKey>,
) -> StoreResult<()> {
    if page_ids.is_empty() {
        return Ok(());
    }
    if actor.is_some_and(|identity| !identity.is_valid()) {
        return Err(StoreError::InvalidState(
            "page access actor is not a normalized identity".into(),
        ));
    }
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare(
            "UPDATE pages \
             SET access_count = access_count + 1, last_accessed_at = ?1 \
             WHERE id = ?2 AND is_latest = 1",
        )?;
        for id in page_ids {
            stmt.execute(params![now, id.as_bytes()])?;
        }
        // Per-operator reinforcement, recorded in the SAME transaction so the
        // scalar and the breakdown cannot drift. Purely additive: the scalar
        // above is what the retention formula still reads by default.
        if let Some(actor) = actor {
            let actor = actor.storage_key();
            // The `WHERE EXISTS` guard is what keeps the documented idempotence
            // for unknown ids: `page_access.page_id` REFERENCES `pages(id)` and
            // the writer connection runs with `foreign_keys` ON, so a bare
            // INSERT for a page deleted between the search and this (detached,
            // post-response) bump would raise a FK violation and roll back the
            // WHOLE batch — costing every other page in the result set its
            // reinforcement. `INSERT OR IGNORE` does not help: it suppresses
            // constraint conflicts, not FK violations. The predicate mirrors the
            // UPDATE above so the scalar and the breakdown cannot drift.
            let mut per_actor = tx.prepare(
                "INSERT INTO page_access (page_id, actor) \
                 SELECT ?1, ?2 \
                 WHERE EXISTS (SELECT 1 FROM pages WHERE id = ?1 AND is_latest = 1) \
                 ON CONFLICT(page_id, actor) DO NOTHING",
            )?;
            for id in page_ids {
                per_actor.execute(params![id.as_bytes(), actor])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// Record one explicit feedback signal against the latest version of a
/// page and update its derived salience, in a single transaction.
///
/// `page_feedback` is the append-only source of truth; `pages.salience`
/// is the derived value the decay formula reads. Returns the page id and
/// the salience after the update, or `None` when the path has no latest
/// version in that scope (idempotent no-op for a deleted page).
#[allow(clippy::too_many_arguments)]
pub fn record_page_feedback(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    path: &PagePath,
    kind: ai_memory_core::FeedbackKind,
    reason: Option<&str>,
    author_id: Option<ai_memory_core::UserId>,
    params: &crate::decay::DecayParams,
) -> StoreResult<Option<(PageId, f64)>> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let existing: Option<(Vec<u8>, Option<f64>)> = tx
        .query_row(
            "SELECT id, salience FROM pages \
             WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND is_latest = 1",
            params![
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                path.as_str()
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((page_id_bytes, current_salience)) = existing else {
        return Ok(None);
    };
    let page_id = PageId::from_slice(&page_id_bytes)?;
    let next_salience = crate::decay::salience_after_feedback(params, current_salience, kind);

    tx.execute(
        "INSERT INTO page_feedback \
         (id, page_id, workspace_id, project_id, kind, reason, salience_after, author_id, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            ai_memory_core::PageFeedbackId::new().as_bytes(),
            page_id.as_bytes(),
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            kind.as_str(),
            reason,
            next_salience,
            author_id.map(|id| id.as_bytes().to_vec()),
            now,
        ],
    )?;
    // Salience rides on the page *version*: a later supersession starts
    // from salience_default again, which is intentional — feedback is a
    // judgement on the content that was read, not on the path forever.
    tx.execute(
        "UPDATE pages SET salience = ?1 WHERE id = ?2",
        params![next_salience, page_id.as_bytes()],
    )?;
    audit(
        &tx,
        "page_feedback",
        Some(workspace_id.as_bytes()),
        Some(project_id.as_bytes()),
        Some(page_id.as_bytes()),
        author_id.as_ref().map(ai_memory_core::UserId::as_bytes),
        now,
    )?;
    tx.commit()?;
    Ok(Some((page_id, next_salience)))
}

/// Record one implicit (normalized query → page) association (#1941, slice 2)
/// and return the association's signal count after the upsert.
///
/// The upsert keys on `(workspace, project, query hash, page version)` and
/// increments `signal_count` only when the writing session differs from
/// `last_session`, so one session repeating the same read contributes at most
/// one association. Like the access-bump reinforcement this is an implicit
/// signal, so it writes no audit row. A `page_id` that is no longer the
/// current version in this scope — rewritten, purged or deleted between the
/// read and this detached write — is a no-op returning `0`, never an error:
/// the association attaches to the version exactly as explicit feedback does.
pub fn record_query_page_signal(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    page_id: PageId,
    query_text: &str,
    session: Option<&str>,
) -> StoreResult<u32> {
    let normalized = crate::query_signals::normalize_query(query_text);
    if normalized.is_empty() {
        return Ok(0);
    }
    let hash = crate::query_signals::query_hash(&normalized);
    // Session keys are client-supplied strings. Store the same `SessionId`
    // the hook ingress derives for that native id: it is bounded (a UUID),
    // and it is what lets `purge_session` find this row and delete the query
    // text the purged session wrote.
    let session: Option<String> =
        session.map(|s| ai_memory_core::SessionId::from_native(s).to_string());
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    // The EXISTS guard is the FK lesson from `bump_access_for_pages_for_actor`:
    // this write is detached from the read that triggered it, so the page may
    // be gone. It must also still be the CURRENT version — an association
    // pointing at a superseded version never boosts anything, and recording
    // one would only orphan text.
    let is_current: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pages \
          WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3 AND is_latest = 1)",
        params![
            page_id.as_bytes(),
            workspace_id.as_bytes(),
            project_id.as_bytes()
        ],
        |row| row.get(0),
    )?;
    if !is_current {
        tx.rollback()?;
        return Ok(0);
    }
    tx.execute(
        "INSERT INTO query_page_signals \
           (workspace_id, project_id, query_hash, page_id, query_text, signal_count, last_session, last_seen) \
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7) \
         ON CONFLICT(workspace_id, project_id, query_hash, page_id) DO UPDATE SET \
           signal_count = CASE WHEN query_page_signals.last_session IS ?6 \
                               THEN query_page_signals.signal_count \
                               ELSE query_page_signals.signal_count + 1 END, \
           query_text = excluded.query_text, \
           last_session = excluded.last_session, \
           last_seen = excluded.last_seen",
        params![
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            &hash[..],
            page_id.as_bytes(),
            normalized,
            session,
            now,
        ],
    )?;
    let count: i64 = tx.query_row(
        "SELECT signal_count FROM query_page_signals \
          WHERE workspace_id = ?1 AND project_id = ?2 AND query_hash = ?3 AND page_id = ?4",
        params![
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            &hash[..],
            page_id.as_bytes()
        ],
        |row| row.get(0),
    )?;
    tx.commit()?;
    Ok(u32::try_from(count.max(0)).unwrap_or(u32::MAX))
}

/// Drop one implicit (normalized query → page) association (#1941): the
/// negative signal a `not_helpful` feedback right after the query sends.
/// Returns whether a row was removed. Removing the row (rather than storing a
/// negative count) keeps the boost one-sided: an association can lose its
/// boost, but a page can never be pushed below where plain ranking put it by
/// this signal.
pub fn forget_query_page_signal(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    page_id: PageId,
    query_text: &str,
) -> StoreResult<bool> {
    let normalized = crate::query_signals::normalize_query(query_text);
    if normalized.is_empty() {
        return Ok(false);
    }
    let hash = crate::query_signals::query_hash(&normalized);
    let removed = conn.execute(
        "DELETE FROM query_page_signals \
          WHERE workspace_id = ?1 AND project_id = ?2 AND query_hash = ?3 AND page_id = ?4",
        params![
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            &hash[..],
            page_id.as_bytes()
        ],
    )?;
    Ok(removed > 0)
}

/// Mark the expected latest page as evicted by the forget sweep.
///
/// The full identity and latest-id check share one transaction so a stale
/// sweep candidate cannot evict a page that was rewritten after selection.
/// `superseded_at` is the decay-tombstone marker; unlike `supersedes`, it is
/// never populated by ordinary page versioning.
pub fn soft_delete_for_decay_if_latest(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    path: &PagePath,
    expected_latest_id: PageId,
) -> StoreResult<bool> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let affected = tx.execute(
        "UPDATE pages \
         SET is_latest = 0, superseded_at = ?1, valid_to = ?1 \
         WHERE id = ?2 \
           AND workspace_id = ?3 \
           AND project_id = ?4 \
           AND path = ?5 \
           AND is_latest = 1",
        params![
            now,
            expected_latest_id.as_bytes(),
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            path.as_str(),
        ],
    )?;
    if affected != 0 {
        // Retirement is supersession for the entity timeline too: an
        // open window on a tombstoned page made `as_of` resurrect
        // retired knowledge forever (post-audit finding). The page-grain
        // window closes in the same statement above (issue #656).
        tx.execute(
            "UPDATE entity_page_links SET superseded_at = ?1 \
             WHERE page_id = ?2 AND superseded_at IS NULL",
            params![now, expected_latest_id.as_bytes()],
        )?;
        audit(
            &tx,
            "soft_delete_for_decay",
            Some(workspace_id.as_bytes()),
            Some(project_id.as_bytes()),
            Some(expected_latest_id.as_bytes()),
            // Decay is a scheduled/admin system operation rather than a
            // user-attributable page edit.
            None,
            now,
        )?;
    }
    tx.commit()?;
    Ok(affected != 0)
}

/// Tombstone the expected latest page whose on-disk file the watcher's
/// reconcile pass found missing on two consecutive passes (see #929 — an
/// opt-in safety net, `[maintenance] reconcile_tombstones_deleted_pages`).
///
/// Same shape as [`soft_delete_for_decay_if_latest`]: the full identity +
/// latest-id check runs in the same transaction as the write, so a page
/// rewritten after the caller last observed it is left untouched. Sets
/// `is_latest = 0` + `superseded_at`/`valid_to`, exactly like decay eviction.
/// The caller (`Wiki::tombstone_missing_page_if_latest`) does not dispatch
/// the admission/mirror webhook chain (this is a background safety net
/// reacting to an already-vanished file, not a user-initiated delete) and
/// never touches the filesystem (there is nothing to touch — the file is
/// already gone).
///
/// The precise durability guarantee (this tombstone is NOT exempt from the
/// aged-tombstone hard-delete sweep — it uses the exact same
/// `hard_delete_after_days`, tier/pin-agnostic path decay eviction does,
/// [`decay_tombstones_before`], [`hard_delete_decayed_page_chain`]): a
/// reconcile tombstone is never itself destroyed while its chain has no
/// successor. If the file comes back, `upsert_page_in_tx`'s resurrection
/// path re-links the new version onto this tombstoned chain via
/// `supersedes` and clears `superseded_at`, so the false positive's history
/// becomes an ordinary, protected supersession-chain member — nothing is
/// left orphaned for the sweep to destroy. Only a chain that is genuinely
/// never rewritten again is eventually hard-deleted, same as any other aged
/// decay tombstone.
pub fn soft_delete_for_reconcile_if_latest(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    path: &PagePath,
    expected_latest_id: PageId,
) -> StoreResult<bool> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let affected = tx.execute(
        "UPDATE pages \
         SET is_latest = 0, superseded_at = ?1, valid_to = ?1 \
         WHERE id = ?2 \
           AND workspace_id = ?3 \
           AND project_id = ?4 \
           AND path = ?5 \
           AND is_latest = 1",
        params![
            now,
            expected_latest_id.as_bytes(),
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            path.as_str(),
        ],
    )?;
    if affected != 0 {
        // Same entity-timeline closure as decay eviction (issue #656): an
        // open window on a tombstoned page must not resurrect retired
        // knowledge under `as_of`.
        tx.execute(
            "UPDATE entity_page_links SET superseded_at = ?1 \
             WHERE page_id = ?2 AND superseded_at IS NULL",
            params![now, expected_latest_id.as_bytes()],
        )?;
        audit(
            &tx,
            "soft_delete_for_reconcile",
            Some(workspace_id.as_bytes()),
            Some(project_id.as_bytes()),
            Some(expected_latest_id.as_bytes()),
            // Background reconcile safety net, not a user-attributable edit —
            // same convention as decay's `None` author.
            None,
            now,
        )?;
    }
    tx.commit()?;
    Ok(affected != 0)
}

/// Delete every version of a page (by path) from the index. Used when the
/// wiki file is removed (`Wiki::delete_page`): the watcher does not handle
/// file deletions, so the derived rows must be dropped explicitly or the
/// page keeps surfacing in search/recent with stale content. FK cascades
/// drop outgoing links + embeddings; the `pages_fts_ad` trigger keeps FTS in
/// sync; incoming links are set to NULL (unresolved). Idempotent; returns
/// `true` when a page existed and was removed, `false` for a no-op delete.
pub fn delete_page(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    path: &PagePath,
    author_id: Option<ai_memory_core::UserId>,
) -> StoreResult<bool> {
    delete_page_inner(conn, workspace_id, project_id, path, None, author_id)
}

/// Delete every version of `path` only when `expected_latest_id` is still its
/// latest version. The comparison and deletion share one transaction so a
/// stale retention candidate cannot remove a page that was refreshed later.
pub fn delete_page_if_latest(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    path: &PagePath,
    expected_latest_id: PageId,
    author_id: Option<ai_memory_core::UserId>,
) -> StoreResult<bool> {
    delete_page_inner(
        conn,
        workspace_id,
        project_id,
        path,
        Some(expected_latest_id),
        author_id,
    )
}

fn delete_page_inner(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    path: &PagePath,
    expected_latest_id: Option<PageId>,
    author_id: Option<ai_memory_core::UserId>,
) -> StoreResult<bool> {
    let tx = conn.transaction()?;
    // Capture the latest page id BEFORE the delete so the audit row can point
    // at it. None when the page is absent (delete is an idempotent no-op).
    let page_id: Option<[u8; 16]> = tx
        .query_row(
            "SELECT id FROM pages WHERE workspace_id = ?1 AND project_id = ?2 \
             AND path = ?3 AND is_latest = 1 LIMIT 1",
            params![
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                path.as_str()
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?
        .and_then(|v| <[u8; 16]>::try_from(v.as_slice()).ok());
    if expected_latest_id
        .as_ref()
        .is_some_and(|expected| page_id.as_ref() != Some(expected.as_bytes()))
    {
        return Ok(false);
    }
    let deleted_trust: Option<TrustClass> = if has_trust_class_column(&tx, "pages") {
        let mut stmt = tx.prepare_cached(
            "SELECT trust_class FROM pages \
             WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3",
        )?;
        let classes = stmt
            .query_map(
                params![
                    workspace_id.as_bytes(),
                    project_id.as_bytes(),
                    path.as_str()
                ],
                |row| row.get::<_, String>(0),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        TrustClass::least_trusted_of(classes.iter().map(|raw| parse_trust_class_str(raw)))
    } else {
        None
    };
    let rows = tx.execute(
        "DELETE FROM pages WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3",
        params![
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            path.as_str()
        ],
    )?;
    if rows > 0 {
        tx.execute(
            "DELETE FROM entities \
             WHERE workspace_id = ?1 AND project_id = ?2 \
               AND NOT EXISTS ( \
                   SELECT 1 FROM entity_page_links l WHERE l.entity_id = entities.id \
               )",
            params![workspace_id.as_bytes(), project_id.as_bytes()],
        )?;
    }
    // Only audit a real deletion — a no-op delete (0 rows) writes nothing, so
    // the trail isn't polluted with idempotent misses.
    if rows > 0 {
        let detail = match deleted_trust {
            Some(tc) => serde_json::json!({
                "portable_key_sha256": portable_key_lineage_digest(
                    workspace_id,
                    project_id,
                    path.as_str(),
                ),
                "trust_class": tc.as_str(),
            })
            .to_string(),
            None => "{}".to_owned(),
        };
        audit_with_detail(
            &tx,
            "delete_page",
            Some(workspace_id.as_bytes()),
            Some(project_id.as_bytes()),
            page_id.as_ref(),
            author_id.as_ref().map(ai_memory_core::UserId::as_bytes),
            Timestamp::now().as_microsecond(),
            &detail,
        )?;
    }
    tx.commit()?;
    Ok(rows > 0)
}

/// Permanently delete one eligible decay tombstone and its ancestry chain.
///
/// The tombstone id, full path identity, cutoff, and current latest-page state
/// are all rechecked in the transaction. This lets the wiki layer remove the
/// authoritative file only when the path has no newer live page, while still
/// allowing an old chain to be cleaned after that path was deliberately
/// recreated. Ordinary supersession rows have `superseded_at IS NULL` and
/// cannot become roots of this deletion.
pub fn hard_delete_decayed_page_chain(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    path: &PagePath,
    tombstone_id: PageId,
    expected_latest_id: Option<PageId>,
    cutoff_us: i64,
) -> StoreResult<usize> {
    let tx = conn.transaction()?;
    let current_latest: Option<Vec<u8>> = tx
        .query_row(
            "SELECT id FROM pages \
             WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND is_latest = 1",
            params![
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                path.as_str()
            ],
            |row| row.get(0),
        )
        .optional()?;
    let expected_latest = expected_latest_id.map(|id| id.as_bytes().to_vec());
    if current_latest != expected_latest {
        return Ok(0);
    }
    let decayed_trust: Option<TrustClass> = if has_trust_class_column(&tx, "pages") {
        let mut stmt = tx.prepare_cached(
            "WITH RECURSIVE decay_chain(id) AS ( \
                 SELECT id FROM pages \
                 WHERE id = ?1 \
                   AND workspace_id = ?2 \
                   AND project_id = ?3 \
                   AND path = ?4 \
                   AND is_latest = 0 \
                   AND superseded_at IS NOT NULL \
                   AND superseded_at <= ?5 \
                 UNION \
                 SELECT parent.id \
                 FROM decay_chain c \
                 JOIN pages child ON child.id = c.id \
                 JOIN pages parent ON parent.id = child.supersedes \
                 WHERE parent.workspace_id = ?2 \
                   AND parent.project_id = ?3 \
                   AND parent.path = ?4 \
             ) \
             SELECT trust_class FROM pages WHERE id IN (SELECT id FROM decay_chain)",
        )?;
        let classes = stmt
            .query_map(
                params![
                    tombstone_id.as_bytes(),
                    workspace_id.as_bytes(),
                    project_id.as_bytes(),
                    path.as_str(),
                    cutoff_us,
                ],
                |row| row.get::<_, String>(0),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        TrustClass::least_trusted_of(classes.iter().map(|raw| parse_trust_class_str(raw)))
    } else {
        None
    };
    let n = tx.execute(
        "WITH RECURSIVE decay_chain(id) AS ( \
             SELECT id FROM pages \
             WHERE id = ?1 \
               AND workspace_id = ?2 \
               AND project_id = ?3 \
               AND path = ?4 \
               AND is_latest = 0 \
               AND superseded_at IS NOT NULL \
               AND superseded_at <= ?5 \
             UNION \
             SELECT parent.id \
             FROM decay_chain c \
             JOIN pages child ON child.id = c.id \
             JOIN pages parent ON parent.id = child.supersedes \
             WHERE parent.workspace_id = ?2 \
               AND parent.project_id = ?3 \
               AND parent.path = ?4 \
         ) \
         DELETE FROM pages WHERE id IN (SELECT id FROM decay_chain)",
        params![
            tombstone_id.as_bytes(),
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            path.as_str(),
            cutoff_us,
        ],
    )?;
    if n > 0 {
        tx.execute(
            "DELETE FROM entities \
             WHERE workspace_id = ?1 AND project_id = ?2 \
               AND NOT EXISTS ( \
                   SELECT 1 FROM entity_page_links l WHERE l.entity_id = entities.id \
               )",
            params![workspace_id.as_bytes(), project_id.as_bytes()],
        )?;
        let detail = match decayed_trust {
            Some(tc) => serde_json::json!({
                "portable_key_sha256": portable_key_lineage_digest(
                    workspace_id,
                    project_id,
                    path.as_str(),
                ),
                "trust_class": tc.as_str(),
            })
            .to_string(),
            None => "{}".to_owned(),
        };
        audit_with_detail(
            &tx,
            "hard_delete_decayed",
            Some(workspace_id.as_bytes()),
            Some(project_id.as_bytes()),
            Some(tombstone_id.as_bytes()),
            None,
            Timestamp::now().as_microsecond(),
            &detail,
        )?;
    }
    tx.commit()?;
    Ok(n)
}

/// One batch of an observation prune, as reported by
/// [`prune_consolidated_observations`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ObservationPruneOutcome {
    /// Observation rows permanently deleted by this batch.
    pub deleted: usize,
    /// Distinct sessions that lost rows in this batch. Returned rather than
    /// counted so a caller looping over batches can deduplicate a session whose
    /// rows straddle a batch boundary.
    pub sessions_touched: Vec<SessionId>,
    /// Sessions whose `ended_observation_count` watermark was lowered back onto
    /// the surviving row count.
    pub sessions_resynced: usize,
}

/// Eligibility shared, byte for byte, by the observation prune and its dry-run
/// count (`ReaderPool::prunable_observation_count`), applied once per distinct
/// candidate session as alias `s`, with `?1` and `?2` naming the project being
/// pruned and `?4` carrying the current time. A consolidation rewrite can
/// supersede the heuristic page named by `summary_page_id`, so eligibility
/// depends on the current head at its path. TTL expiry hides the head before
/// the sweep can remove it. For sessions that crossed repositories, each
/// project's summary distills only that project's rows, so the head must live
/// in the project being pruned. A queued job still needs its raw capture, and
/// an ended session whose observation count advanced has resumed but not yet
/// reached the next consolidation enqueue.
pub(crate) const OBSERVATION_PRUNE_SESSION_GUARD_SQL: &str = "EXISTS ( \
    SELECT 1 FROM pages pointer \
    JOIN pages head ON head.path = pointer.path \
    WHERE pointer.id = s.summary_page_id \
      AND head.workspace_id = ?1 AND head.project_id = ?2 AND head.is_latest = 1 \
      AND (head.expires_at IS NULL OR head.expires_at > ?4) \
) AND NOT EXISTS ( \
    SELECT 1 FROM session_consolidation_jobs j \
    WHERE j.session_id = s.id \
      AND j.state IN ('pending', 'running') \
) AND s.ended_observation_count >= ( \
    SELECT COUNT(*) FROM observations current \
    WHERE current.session_id = s.id \
)";

/// Delete one bounded batch of tool references for old calls in closed sessions.
/// Calls and session totals are retained.
///
/// # Errors
/// Propagates SQLite errors.
pub fn prune_token_call_tools(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    cutoff_us: i64,
    batch: usize,
) -> StoreResult<usize> {
    if batch == 0 {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let n = tx.execute("DELETE FROM token_call_tools WHERE (session_id, call_id, tool_id, relation) IN (SELECT t.session_id, t.call_id, t.tool_id, t.relation FROM sessions s JOIN token_calls c ON c.session_id=s.id JOIN token_call_tools t ON t.session_id=c.session_id AND t.call_id=c.call_id WHERE s.workspace_id=?1 AND s.project_id=?2 AND s.ended_at IS NOT NULL AND c.observed_at < ?3 LIMIT ?4)", params![workspace_id.as_bytes(), project_id.as_bytes(), cutoff_us, i64::try_from(batch).unwrap_or(i64::MAX)])?;
    tx.commit()?;
    Ok(n)
}

/// Permanently delete one bounded batch of raw observations belonging to
/// sessions that were already distilled into a live summary page.
///
/// Raw capture is the store's growth driver, but it is also the only input
/// consolidation, auto-improvement and the `raw_hits` fallback have. Deleting
/// it is safe exactly when its durable distillation still exists, so the
/// predicate requires a live head, in this project, at the path
/// `sessions.summary_page_id` — the marker [`end_session_row`] writes — names
/// ([`OBSERVATION_PRUNE_SESSION_GUARD_SQL`] says why the pointer's own row is
/// not enough, and why another project's page does not count). An expired or
/// evicted head leaves the session's raw capture as its fallback. A
/// page hard-deleted by the same sweep is excluded for free, because the
/// `ON DELETE SET NULL` foreign key has already cleared the pointer. A session
/// with no `sessions` row, or one that never ended, matches nothing and can
/// never be pruned.
///
/// A session with a consolidation job the worker can still claim is excluded
/// by [`OBSERVATION_PRUNE_SESSION_GUARD_SQL`] even when every other predicate
/// holds: that job — a `pending` row (a transient failure is recorded as a
/// `pending` retry, not `failed`) or a `running` row whose stale lease the
/// next claim reclaims — still reads the raw capture to consolidate the
/// session, and pruning underneath it would consolidate a truncated session.
/// `completed`, `failed` and `superseded` rows are terminal for the automatic
/// worker and block nothing.
///
/// The same guard excludes a resumed session before its next job exists.
/// `ended_observation_count` is the generation covered by its latest end; a
/// larger live count means new capture has arrived and is not yet represented
/// by the session-end page/queue state.
///
/// `ORDER BY created_at` makes the batching deterministic: a run interrupted
/// halfway leaves a clean age boundary rather than holes, so the next run
/// resumes on a store whose invariant ("everything older than X is gone for
/// consolidated sessions") is still one comparison.
///
/// The watermark resync is not optional. `session_end_disposition` compares a
/// live `COUNT(*)` against the persisted `sessions.ended_observation_count`;
/// leaving the watermark above reality would make a resumed session's genuinely
/// new work read as `AlreadyEnded` and never be re-consolidated. The
/// `ended_observation_count > (…)` guard keeps the repair idempotent and
/// one-directional — it can only lower a watermark that is now above reality.
/// Bounding it to the ids the delete returned also repairs sessions whose row
/// lives in a different scope than the observations being pruned.
pub fn prune_consolidated_observations(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    cutoff_us: i64,
    batch: usize,
) -> StoreResult<ObservationPruneOutcome> {
    if batch == 0 {
        return Ok(ObservationPruneOutcome::default());
    }
    let tx = conn.transaction()?;
    let mut deleted = 0usize;
    let mut sessions: BTreeSet<Vec<u8>> = BTreeSet::new();
    {
        let guard = OBSERVATION_PRUNE_SESSION_GUARD_SQL;
        let mut stmt = tx.prepare(&format!(
            "WITH candidate_sessions AS ( \
                 SELECT DISTINCT session_id FROM observations \
                 WHERE workspace_id = ?1 AND project_id = ?2 AND created_at < ?3 \
             ), eligible_sessions AS MATERIALIZED ( \
                 SELECT s.id FROM candidate_sessions candidate \
                 JOIN sessions s ON s.id = candidate.session_id \
                 WHERE {guard} \
             ) \
             DELETE FROM observations \
             WHERE id IN ( \
                 SELECT o.id FROM observations o \
                 JOIN eligible_sessions eligible ON eligible.id = o.session_id \
                 WHERE o.workspace_id = ?1 \
                   AND o.project_id = ?2 \
                   AND o.created_at < ?3 \
                 ORDER BY o.created_at \
                 LIMIT ?5 \
             ) \
             RETURNING session_id",
        ))?;
        let rows = stmt.query_map(
            params![
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                cutoff_us,
                crate::reader::now_us(),
                u64::try_from(batch).unwrap_or(u64::MAX),
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        for row in rows {
            sessions.insert(row?);
            deleted += 1;
        }
    }
    let mut sessions_touched = Vec::with_capacity(sessions.len());
    let mut sessions_resynced = 0usize;
    if deleted > 0 {
        for session_id in &sessions {
            sessions_touched.push(SessionId::from_slice(session_id)?);
            sessions_resynced += tx.execute(
                "UPDATE sessions \
                 SET ended_observation_count = ( \
                         SELECT COUNT(*) FROM observations o WHERE o.session_id = sessions.id \
                     ) \
                 WHERE id = ?1 \
                   AND ended_observation_count > ( \
                         SELECT COUNT(*) FROM observations o WHERE o.session_id = sessions.id \
                     )",
                params![session_id],
            )?;
        }
        audit_with_detail(
            &tx,
            "prune_observations",
            Some(workspace_id.as_bytes()),
            Some(project_id.as_bytes()),
            None,
            None,
            Timestamp::now().as_microsecond(),
            &format!("{{\"deleted\":{deleted}}}"),
        )?;
    }
    tx.commit()?;
    Ok(ObservationPruneOutcome {
        deleted,
        sessions_touched,
        sessions_resynced,
    })
}

/// Insert a new handoff in state=open.
pub fn insert_handoff(conn: &mut Connection, h: &NewHandoff) -> StoreResult<HandoffId> {
    let tx = conn.transaction()?;
    let id = insert_handoff_row(&tx, h, false)?;
    tx.commit()?;
    Ok(id)
}

/// Insert an explicit (`memory_handoff_begin`) handoff in state=open.
///
/// It stays manual whatever `from_session_id` it carries: project-wide for cwd
/// matching, preferred over automatic batons, and never refreshed or swept by
/// them. When it names its source session, that session's own open automatic
/// batons (a turn checkpoint's, say) are retired in the same transaction: the
/// explicit wrap-up supersedes them, and they would otherwise surface later as
/// stale pending handoffs (#2012). The caller must have checked that the
/// session is the caller's own, in this scope.
pub fn insert_manual_handoff(conn: &mut Connection, h: &NewHandoff) -> StoreResult<HandoffId> {
    let tx = conn.transaction()?;
    let id = insert_handoff_row(&tx, h, true)?;
    if let Some(session_id) = h.from_session_id.as_ref() {
        let expired = tx.execute(
            "UPDATE handoffs SET state = 'expired' \
             WHERE from_session_id = ?1 AND workspace_id = ?2 AND project_id = ?3 \
               AND manual = 0 AND state = 'open'",
            params![
                session_id.as_bytes(),
                h.workspace_id.as_bytes(),
                h.project_id.as_bytes()
            ],
        )?;
        if expired > 0 {
            audit(
                &tx,
                "expire_superseded_handoffs",
                Some(h.workspace_id.as_bytes()),
                Some(h.project_id.as_bytes()),
                None,
                None,
                Timestamp::now().as_microsecond(),
            )?;
        }
    }
    tx.commit()?;
    Ok(id)
}

/// Publish a live session's turn-checkpoint baton.
///
/// A session that publishes a baton per completed turn keeps ONE open row:
/// its own unclaimed baton is refreshed in place (same id, new content and
/// timestamp) instead of expiring it and inserting another every turn. The
/// session must still be open and the baton must carry the session row's own
/// scope and owner, the same contract as [`end_session_with_handoff`]; a
/// checkpoint that lost the race with the session's end, or with a purge,
/// returns `None` and touches nothing, so it can neither retire the end's
/// baton nor resurrect a claimed one. A session that still has an open
/// explicit handoff of its own also gets `None`: the checkpoint keeps that
/// wrap-up instead of writing a template baton beside it (#2012).
pub fn checkpoint_session_handoff(
    conn: &mut Connection,
    handoff: &NewHandoff,
) -> StoreResult<Option<HandoffId>> {
    let Some(session_id) = handoff.from_session_id.as_ref() else {
        return Err(StoreError::InvalidState(
            "checkpoint handoff has no source session".into(),
        ));
    };
    let tx = conn.transaction()?;
    let live: Option<(Vec<u8>, Vec<u8>, Option<String>)> = tx
        .query_row(
            "SELECT workspace_id, project_id, actor_user FROM sessions \
             WHERE id = ?1 AND ended_at IS NULL",
            params![session_id.as_bytes()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((workspace_id, project_id, actor_user)) = live else {
        return Ok(None);
    };
    if workspace_id.as_slice() != handoff.workspace_id.as_bytes()
        || project_id.as_slice() != handoff.project_id.as_bytes()
        || actor_user != handoff.owner_user
    {
        return Err(StoreError::InvalidState(
            "checkpoint handoff scope or owner does not match its session".into(),
        ));
    }
    if session_has_open_manual_handoff(&tx, handoff)? {
        return Ok(None);
    }
    let existing: Option<Vec<u8>> = tx
        .query_row(
            "SELECT id FROM handoffs \
             WHERE from_session_id = ?1 AND workspace_id = ?2 AND project_id = ?3 \
               AND owner_user IS ?4 AND state = 'open' AND manual = 0 \
             ORDER BY created_at DESC LIMIT 1",
            params![
                session_id.as_bytes(),
                workspace_id,
                project_id,
                actor_user.as_deref()
            ],
            |r| r.get(0),
        )
        .optional()?;
    let id = match existing {
        Some(id) => {
            let id = HandoffId::from_slice(&id)?;
            refresh_handoff_row(&tx, &id, handoff)?;
            id
        }
        None => insert_handoff_row(&tx, handoff, false)?,
    };
    tx.commit()?;
    Ok(Some(id))
}

/// Atomically stamp a session ended and insert its automatic handoff.
///
/// A failed handoff insert rolls the end stamp back, so a keyed retry can run
/// the complete SessionEnd path instead of observing a partially ended session.
pub fn end_session_with_handoff(
    conn: &mut Connection,
    session_id: &SessionId,
    summary_page_id: Option<&PageId>,
    handoff: &NewHandoff,
) -> StoreResult<HandoffId> {
    if handoff.from_session_id.as_ref() != Some(session_id) {
        return Err(StoreError::InvalidState(
            "automatic handoff source does not match the ended session".into(),
        ));
    }
    let tx = conn.transaction()?;
    let session_scope: Option<(Vec<u8>, Vec<u8>, Option<String>)> = tx
        .query_row(
            "SELECT workspace_id, project_id, actor_user FROM sessions WHERE id = ?1",
            params![session_id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((workspace_id, project_id, actor_user)) = session_scope else {
        return Err(StoreError::InvalidState(
            "cannot end a missing session with an automatic handoff".into(),
        ));
    };
    if workspace_id.as_slice() != handoff.workspace_id.as_bytes()
        || project_id.as_slice() != handoff.project_id.as_bytes()
    {
        return Err(StoreError::InvalidState(
            "automatic handoff scope does not match the ended session".into(),
        ));
    }
    if actor_user != handoff.owner_user {
        return Err(StoreError::InvalidState(
            "automatic handoff owner does not match the ended session".into(),
        ));
    }
    end_session_row(&tx, session_id, summary_page_id, None)?;
    let id = insert_handoff_row(&tx, handoff, false)?;
    tx.commit()?;
    Ok(id)
}

/// Store-boundary bound for a single handoff prose field. Generous
/// (16 KiB, matching the observation body) — a backstop against
/// unbounded content, not a functional cap; callers cap tighter.
const HANDOFF_FIELD_MAX_BYTES: usize = 16 * 1024;
/// Store-boundary bound on the number of items in a handoff list field.
const HANDOFF_LIST_MAX_ITEMS: usize = 256;

fn bound_handoff_field(value: &str) -> String {
    ai_memory_core::truncate_utf8_bytes(value, HANDOFF_FIELD_MAX_BYTES)
}

fn bound_handoff_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .take(HANDOFF_LIST_MAX_ITEMS)
        .map(|s| bound_handoff_field(s))
        .collect()
}

/// A handoff's prose and cwd in their stored form.
struct HandoffFields {
    summary: String,
    open_questions: String,
    next_steps: String,
    files_touched: String,
    cwd: Option<String>,
}

fn handoff_fields(h: &NewHandoff) -> StoreResult<HandoffFields> {
    // Store-boundary bound (defense in depth): the MCP/hook callers already
    // scrub and cap handoff prose, but the store is the last gate before
    // durable persistence — mirror the observation body's bound so a caller
    // that ever forgets cannot write unbounded content to the DB. Generous
    // enough never to fire under the callers' tighter caps.
    //
    // Normalize the stored cwd: strip trailing path separators (keep a bare root
    // as "/"). The hook extractor preserves whatever the agent payload sent,
    // so this single write point guarantees a consistent stored form for both
    // manual and auto (SessionEnd) handoffs, keeping the next session's
    // path-boundary match robust to trailing slash/backslash drift.
    Ok(HandoffFields {
        summary: bound_handoff_field(&h.summary),
        open_questions: serde_json::to_string(&bound_handoff_list(&h.open_questions))?,
        next_steps: serde_json::to_string(&bound_handoff_list(&h.next_steps))?,
        files_touched: serde_json::to_string(&bound_handoff_list(&h.files_touched))?,
        cwd: h.cwd.as_ref().map(|p| {
            let s = p.to_string_lossy();
            let trimmed = s.trim_end_matches(['/', '\\']);
            if trimmed.is_empty() {
                "/".to_string()
            } else {
                trimmed.to_string()
            }
        }),
    })
}

/// A newer automatic handoff from the exact same cwd is the only one that
/// can ever win there, even before a SessionStart occurs. Bound abandoned
/// same-directory sessions without touching deliberate manual handoffs or
/// independent parent/sibling cwd scopes — and without crossing an operator
/// boundary: the same directory inside a shared container is the norm, so
/// owner equality is the only thing keeping one operator's SessionEnd from
/// retiring another's pending baton. `keep` spares the baton being refreshed.
///
/// Another session that is still open owns its turn-checkpoint baton and
/// refreshes it itself, so it is spared too: with parallel sessions in one
/// directory, every completed turn would otherwise retire the others' batons.
fn expire_same_cwd_auto_handoffs(
    conn: &Transaction<'_>,
    h: &NewHandoff,
    cwd: Option<&str>,
    keep: Option<&HandoffId>,
    now: i64,
) -> StoreResult<()> {
    // Preserve the original cwd for display. Only drive and UNC paths get
    // SQLite's ASCII-only NOCASE comparison, matching the reader on any host.
    let windows_cwd = cwd
        .map(crate::reader::normalize_cwd)
        .filter(|path| crate::reader::is_windows_style_path(path));
    let expired = conn.execute(
        "UPDATE handoffs SET state = 'expired' \
         WHERE workspace_id = ?1 AND project_id = ?2 \
           AND state = 'open' AND from_session_id IS NOT NULL AND manual = 0 \
           AND (cwd IS ?3 OR (?7 IS NOT NULL AND \
                rtrim(replace(cwd, '\\', '/'), '/') = ?7 COLLATE NOCASE)) \
           AND owner_user IS ?4 AND id IS NOT ?5 \
           AND (from_session_id IS ?6 OR NOT EXISTS ( \
               SELECT 1 FROM sessions s \
               WHERE s.id = handoffs.from_session_id AND s.ended_at IS NULL))",
        params![
            h.workspace_id.as_bytes(),
            h.project_id.as_bytes(),
            cwd,
            h.owner_user.as_deref(),
            keep.map(HandoffId::as_bytes),
            h.from_session_id.as_ref().map(|s| &s.as_bytes()[..]),
            windows_cwd.as_deref()
        ],
    )?;
    if expired > 0 {
        audit(
            conn,
            "expire_superseded_handoffs",
            Some(h.workspace_id.as_bytes()),
            Some(h.project_id.as_bytes()),
            None,
            None,
            now,
        )?;
    }
    Ok(())
}

/// Rewrite an open automatic handoff with a newer checkpoint of the same
/// session, as if it had just been inserted.
fn refresh_handoff_row(conn: &Transaction<'_>, id: &HandoffId, h: &NewHandoff) -> StoreResult<()> {
    let now = Timestamp::now().as_microsecond();
    let fields = handoff_fields(h)?;
    expire_same_cwd_auto_handoffs(conn, h, fields.cwd.as_deref(), Some(id), now)?;
    conn.execute(
        "UPDATE handoffs SET cwd = ?2, summary = ?3, open_questions = ?4, next_steps = ?5, \
         files_touched = ?6, created_at = ?7 WHERE id = ?1 AND state = 'open'",
        params![
            id.as_bytes(),
            fields.cwd,
            fields.summary,
            fields.open_questions,
            fields.next_steps,
            fields.files_touched,
            now
        ],
    )?;
    audit(
        conn,
        "refresh_handoff",
        Some(h.workspace_id.as_bytes()),
        Some(h.project_id.as_bytes()),
        None,
        None,
        now,
    )?;
    Ok(())
}

fn insert_handoff_row(
    conn: &Transaction<'_>,
    h: &NewHandoff,
    manual: bool,
) -> StoreResult<HandoffId> {
    validate_identity_storage_key(h.owner_user.as_deref(), "handoff owner")?;
    let id = HandoffId::new();
    let now = Timestamp::now().as_microsecond();
    let HandoffFields {
        summary,
        open_questions: open_q,
        next_steps: next_s,
        files_touched: files,
        cwd,
    } = handoff_fields(h)?;
    let from_session: Option<&[u8]> = h.from_session_id.as_ref().map(|s| &s.as_bytes()[..]);
    let from_agent = h.from_agent.as_str();
    let to_agent = h.to_agent.map(AgentKind::as_str);
    if from_session.is_some() && !manual {
        expire_same_cwd_auto_handoffs(conn, h, cwd.as_deref(), None, now)?;
    }
    // Insert + audit atomically. Handoffs are keyed by agent/session, not a DB
    // user, so the audit author is NULL — the row records the lifecycle event
    // (op + workspace/project + time), not an operator identity.
    conn.execute(
        "INSERT INTO handoffs \
         (id, workspace_id, project_id, from_session_id, from_agent, to_agent, cwd, summary, \
          open_questions, next_steps, files_touched, state, created_at, owner_user, manual) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'open', ?12, ?13, ?14)",
        params![
            id.as_bytes(),
            h.workspace_id.as_bytes(),
            h.project_id.as_bytes(),
            from_session,
            from_agent,
            to_agent,
            cwd,
            summary,
            open_q,
            next_s,
            files,
            now,
            // NULL owner = shared with the whole project: what a caller with no
            // actor writes, and what every pre-V39 row already looks like.
            h.owner_user.as_deref(),
            manual,
        ],
    )?;
    audit(
        conn,
        "insert_handoff",
        Some(h.workspace_id.as_bytes()),
        Some(h.project_id.as_bytes()),
        None,
        None,
        now,
    )?;
    Ok(id)
}

/// Mark a handoff accepted by `accepting_agent` / `accepting_session`.
///
/// Returns whether this call is the one that actually claimed it: `false` means
/// the row was already accepted/expired, or its owner does not admit this
/// caller. Callers must not hand the body to the agent on `false`, or a lost
/// race delivers the same baton twice.
///
/// `receiving_cwd` is where the *claiming* session is starting, not where the
/// claimed handoff came from; it bounds the post-claim sweep of stale automatic
/// handoffs.
pub fn accept_handoff(conn: &mut Connection, acceptance: &HandoffAcceptance) -> StoreResult<bool> {
    let tx = conn.transaction()?;
    let claimed = accept_handoff_in_transaction(&tx, acceptance, None)?;
    tx.commit()?;
    Ok(claimed)
}

/// Claim one handoff inside `tx`.
///
/// `busy_since` (microseconds) is the automatic-delivery cutoff: when set, a
/// baton whose source session is still open and captured anything after it is
/// not claimed, and the post-claim sweep retires older batons of quiet open
/// sessions too. `None` (an explicit accept) claims regardless and spares
/// every open session's baton from the sweep.
pub(crate) fn accept_handoff_in_transaction(
    tx: &Transaction<'_>,
    acceptance: &HandoffAcceptance,
    busy_since: Option<i64>,
) -> StoreResult<bool> {
    let HandoffAcceptance {
        handoff_id,
        workspace_id,
        project_id,
        accepting_agent,
        accepting_session,
        accepting_user,
        owner_filter,
        receiving_cwd,
    } = acceptance;
    let accepting_user = accepting_user.as_deref();
    validate_identity_storage_key(accepting_user, "accepting handoff operator")?;
    match (owner_filter, accepting_user) {
        (OwnerFilter::User(expected), Some(actual)) if expected != actual => {
            return Err(StoreError::InvalidState(
                "accepting handoff operator does not match its owner filter".into(),
            ));
        }
        (OwnerFilter::User(_), None) => {
            return Err(StoreError::InvalidState(
                "an owner-scoped handoff claim requires an accepting operator".into(),
            ));
        }
        (OwnerFilter::Unattributed, Some(_)) => {
            return Err(StoreError::InvalidState(
                "an unattributed handoff claim cannot record a named operator".into(),
            ));
        }
        _ => {}
    }
    let now = Timestamp::now().as_microsecond();
    let agent = accepting_agent.as_str();
    let session: Option<&[u8]> = accepting_session.as_ref().map(|s| &s.as_bytes()[..]);
    if let Some(accepting_session) = accepting_session {
        let receiver: Option<(bool, bool)> = tx
            .query_row(
                "SELECT workspace_id = ?2 AND project_id = ?3 AND agent_kind = ?4, \
                        ended_at IS NULL \
                 FROM sessions WHERE id = ?1",
                params![
                    accepting_session.as_bytes(),
                    workspace_id.as_bytes(),
                    project_id.as_bytes(),
                    accepting_agent.as_str(),
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((matching_scope_and_agent, open)) = receiver else {
            return Err(StoreError::InvalidState(
                "handoff receiver session does not exist".into(),
            ));
        };
        if !matching_scope_and_agent {
            return Err(StoreError::InvalidState(
                "handoff receiver session does not match the accepting scope and agent".into(),
            ));
        }
        let already_claimed: bool = tx.query_row(
            "SELECT EXISTS( \
                 SELECT 1 FROM handoffs \
                 WHERE state = 'accepted' AND accepted_by_session = ?1 \
             )",
            params![accepting_session.as_bytes()],
            |row| row.get(0),
        )?;
        if already_claimed {
            // SessionStart can be retried. One receiver must never consume a
            // second baton, or an empty end could return only one and strand
            // the first accepted row.
            return Ok(false);
        }
        if !open {
            if accepting_agent.reuses_session_id_after_end() {
                // Grok reuses the session id after SessionEnd when the same
                // conversation restarts. The row is the receiver, not a corpse,
                // as long as it has not already taken a baton (guarded above).
                tx.execute(
                    "UPDATE sessions SET ended_at = NULL WHERE id = ?1",
                    params![accepting_session.as_bytes()],
                )?;
            } else {
                // For every other agent an ended session is final: a late or
                // out-of-order startup fetch must not rebind it to a new
                // handoff (keeps a lifecycle-only receiver from reclaiming
                // after it released and ended).
                return Err(StoreError::InvalidState(
                    "an ended session cannot accept a handoff".into(),
                ));
            }
        }
    }
    let metadata = tx
        .query_row(
            "SELECT from_session_id IS NOT NULL AND manual = 0, cwd, created_at, owner_user, \
                    manual = 0 AND EXISTS (SELECT 1 FROM sessions s \
                            WHERE s.id = handoffs.from_session_id AND s.ended_at IS NULL \
                              AND EXISTS (SELECT 1 FROM observations o \
                                          WHERE o.session_id = s.id AND o.created_at > ?4)) \
             FROM handoffs \
             WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3 AND state = 'open'",
            params![
                handoff_id.as_bytes(),
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                busy_since.unwrap_or(i64::MAX),
            ],
            |row| {
                Ok((
                    row.get::<_, bool>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((automatic, cwd, created_at, owner_user, source_busy)) = metadata else {
        return Ok(false);
    };
    // Startup selection happens on a reader before this claim; the source may
    // have resumed (or refreshed this very baton) in between. Re-checked here,
    // in the claim's transaction, so a session in use never loses its baton.
    if source_busy {
        return Ok(false);
    }
    // The ownership check rides along in the UPDATE's WHERE rather than being a
    // separate read: the claim stays a single atomic compare-and-set (only one
    // racing session can flip 'open' -> 'accepted'), and a caller who is not
    // allowed to take this baton simply changes 0 rows.
    let owner_clause = match owner_filter {
        OwnerFilter::Any => "",
        OwnerFilter::User(_) => " AND (owner_user IS NULL OR owner_user = ?8)",
        OwnerFilter::Unattributed => " AND owner_user IS NULL",
    };
    let sql = format!(
        "UPDATE handoffs SET state = 'accepted', accepted_by = ?1, accepted_at = ?2, \
         accepted_by_session = ?3, accepted_by_user = ?4 \
         WHERE id = ?5 AND workspace_id = ?6 AND project_id = ?7 \
           AND state = 'open'{owner_clause}"
    );
    let changed = match owner_filter {
        OwnerFilter::User(user) => tx.execute(
            &sql,
            params![
                agent,
                now,
                session,
                accepting_user,
                handoff_id.as_bytes(),
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                user
            ],
        )?,
        _ => tx.execute(
            &sql,
            params![
                agent,
                now,
                session,
                accepting_user,
                handoff_id.as_bytes(),
                workspace_id.as_bytes(),
                project_id.as_bytes(),
            ],
        )?,
    };
    // Only a real state transition ('open' -> 'accepted') is audited.
    if changed > 0 {
        // The receiver took a baton, so the generation the sweep closed is
        // over and its new work must be reviewable when it ends, including
        // through the idle-end, which never reaches `end_session_row`. This
        // waits for the transition because a refused accept also commits: a
        // session that lost the race resumed nothing and stays parked.
        if let Some(accepting_session) = accepting_session {
            clear_abandoned_sweep_claim(tx, accepting_session)?;
        }
        audit(
            tx,
            "accept_handoff",
            Some(workspace_id.as_bytes()),
            Some(project_id.as_bytes()),
            None,
            None,
            now,
        )?;
        if automatic {
            // The sweep inherits the claimed handoff's owner: retiring stale
            // batons must never reach across an operator boundary, or one
            // person's session start silently destroys another's pending
            // handoff — a worse failure than the misdelivery ownership exists
            // to prevent, because nothing is delivered at all.
            let expired = expire_superseded_auto_handoffs(
                tx,
                handoff_id,
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                cwd.as_deref(),
                created_at,
                receiving_cwd.as_deref(),
                owner_user.as_deref(),
                busy_since,
            )?;
            if expired > 0 {
                audit(
                    tx,
                    "expire_superseded_handoffs",
                    Some(workspace_id.as_bytes()),
                    Some(project_id.as_bytes()),
                    None,
                    None,
                    now,
                )?;
            }
        }
    }
    Ok(changed > 0)
}

fn validate_identity_storage_key(value: Option<&str>, label: &str) -> StoreResult<()> {
    if value.is_some_and(|value| IdentityKey::from_storage_key(value).is_none()) {
        return Err(StoreError::InvalidState(format!(
            "{label} is not a qualified identity storage key"
        )));
    }
    Ok(())
}

/// Expire older automatic handoffs that were eligible for the same receiving
/// cwd as the accepted handoff. Manual and sibling-directory handoffs are
/// deliberately excluded, and so is every handoff belonging to a different
/// operator: a NULL owner is visible to *everyone*, so expiring one on Alice's
/// behalf would take it away from Bob too. Equality on `owner_user` keeps the
/// unattributed single-operator case (every row NULL) behaving exactly as it
/// does without ownership.
///
/// A session that is still open and in use keeps its baton: it belongs to work
/// in progress and is refreshed by it. "In use" means it captured anything
/// after `busy_since`; without a cutoff every open session is spared. A quiet
/// open session is superseded like an ended one, so abandoned conversations
/// that never end cannot pile up and surface one by one to later sessions.
#[allow(clippy::too_many_arguments)]
fn expire_superseded_auto_handoffs(
    tx: &Transaction<'_>,
    accepted_id: &HandoffId,
    workspace_id: &[u8],
    project_id: &[u8],
    accepted_cwd: Option<&str>,
    accepted_created_at: i64,
    receiving_cwd: Option<&str>,
    accepted_owner: Option<&str>,
    busy_since: Option<i64>,
) -> StoreResult<usize> {
    let receiving_cwd = receiving_cwd.or(accepted_cwd);
    let accepted_key = crate::reader::handoff_selection_key(
        false,
        accepted_created_at,
        accepted_cwd,
        *accepted_id,
    );
    let mut stmt = tx.prepare(
        "SELECT id, cwd, created_at FROM handoffs \
         WHERE workspace_id = ?1 AND project_id = ?2 \
           AND state = 'open' AND from_session_id IS NOT NULL AND manual = 0 \
           AND owner_user IS ?3 \
           AND NOT EXISTS (SELECT 1 FROM sessions s \
                           WHERE s.id = handoffs.from_session_id AND s.ended_at IS NULL \
                             AND (?4 IS NULL OR EXISTS (SELECT 1 FROM observations o \
                                   WHERE o.session_id = s.id AND o.created_at > ?4)))",
    )?;
    let rows = stmt.query_map(
        params![workspace_id, project_id, accepted_owner, busy_since],
        |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
            ))
        },
    )?;
    let mut ids = Vec::new();
    for row in rows {
        let (id_bytes, cwd, created_at) = row?;
        let id = HandoffId::from_slice(&id_bytes)?;
        if crate::reader::auto_handoff_matches_cwd(cwd.as_deref(), receiving_cwd)
            && crate::reader::handoff_selection_key(false, created_at, cwd.as_deref(), id)
                < accepted_key
        {
            ids.push(id_bytes);
        }
    }
    drop(stmt);

    let mut expired = 0;
    for chunk in ids.chunks(500) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        expired += tx.execute(
            &format!(
                "UPDATE handoffs SET state = 'expired' \
                 WHERE state = 'open' AND id IN ({placeholders})"
            ),
            rusqlite::params_from_iter(chunk.iter().map(Vec::as_slice)),
        )?;
    }
    Ok(expired)
}

/// Expire every open handoff in one scope, optionally only those older than
/// `older_than_us`. Returns how many rows changed.
///
/// # Why this ignores the automatic expiry's exemptions
///
/// [`expire_superseded_auto_handoffs`] deliberately spares two kinds of open
/// handoff: manual ones (`from_session_id IS NULL`, written by a person on
/// purpose) and ones whose `cwd` does not match the accepting session's. Those
/// exemptions are correct for an automatic sweep triggered by an unrelated
/// accept.
///
/// They also mean the leftover backlog consists, by construction, of exactly
/// the handoffs the sweep will never touch. An operator-driven bulk expiry
/// that honoured the same exemptions would therefore expire nothing at all —
/// it would be a no-op for the only situation it exists to resolve. So this
/// applies to every open handoff in scope, which is what an operator asking to
/// clear a backlog is asking for.
///
/// Owner scoping still applies, and lives inside the `UPDATE` rather than a
/// preceding read, so expiring another user's baton is a zero-row no-op rather
/// than a read-then-write race — the same shape [`cancel_handoff`] uses.
///
/// This is a state change, not a delete: the summary, provenance and
/// timestamps survive. An expired handoff simply stops being consumable.
///
/// # Errors
/// Propagates SQL errors.
pub fn expire_open_handoffs(
    conn: &mut Connection,
    workspace_id: &WorkspaceId,
    project_id: &ProjectId,
    owner_filter: &OwnerFilter,
    older_than_us: Option<i64>,
    author_id: Option<ai_memory_core::UserId>,
) -> StoreResult<u64> {
    let tx = conn.transaction()?;
    let owner_clause = match owner_filter {
        OwnerFilter::Any => "",
        OwnerFilter::User(_) => " AND (owner_user IS NULL OR owner_user = :owner)",
        OwnerFilter::Unattributed => " AND owner_user IS NULL",
    };
    let age_clause = if older_than_us.is_some() {
        " AND created_at <= :cutoff"
    } else {
        ""
    };
    let sql = format!(
        "UPDATE handoffs SET state = 'expired' \
         WHERE workspace_id = :ws AND project_id = :proj \
           AND state = 'open'{owner_clause}{age_clause}"
    );

    let ws_bytes: Vec<u8> = workspace_id.as_bytes().to_vec();
    let proj_bytes: Vec<u8> = project_id.as_bytes().to_vec();
    let mut params: Vec<(&str, &dyn rusqlite::ToSql)> = vec![
        (":ws", &ws_bytes as &dyn rusqlite::ToSql),
        (":proj", &proj_bytes as &dyn rusqlite::ToSql),
    ];
    let owner_value;
    if let OwnerFilter::User(user) = owner_filter {
        owner_value = user.clone();
        params.push((":owner", &owner_value as &dyn rusqlite::ToSql));
    }
    let cutoff_value;
    if let Some(cutoff) = older_than_us {
        cutoff_value = cutoff;
        params.push((":cutoff", &cutoff_value as &dyn rusqlite::ToSql));
    }

    let changed = tx.execute(&sql, params.as_slice())? as u64;

    if changed > 0 {
        audit_with_detail(
            &tx,
            "expire_open_handoffs",
            Some(workspace_id.as_bytes()),
            Some(project_id.as_bytes()),
            None,
            author_id.as_ref().map(ai_memory_core::UserId::as_bytes),
            Timestamp::now().as_microsecond(),
            &format!("{{\"expired\":{changed}}}"),
        )?;
    }
    tx.commit()?;
    Ok(changed)
}

/// Mark an open handoff expired so it will no longer be consumed.
pub fn cancel_handoff(
    conn: &mut Connection,
    handoff_id: &HandoffId,
    workspace_id: &WorkspaceId,
    project_id: &ProjectId,
    owner_filter: &OwnerFilter,
) -> StoreResult<bool> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    // Same reasoning as the accept path: the owner predicate lives in the
    // UPDATE so cancelling somebody else's baton is a 0-row no-op instead of a
    // read-then-write race.
    let owner_clause = match owner_filter {
        OwnerFilter::Any => "",
        OwnerFilter::User(_) => " AND (owner_user IS NULL OR owner_user = ?4)",
        OwnerFilter::Unattributed => " AND owner_user IS NULL",
    };
    let sql = format!(
        "UPDATE handoffs SET state = 'expired' \
         WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3 \
           AND state = 'open'{owner_clause}"
    );
    let changed = match owner_filter {
        OwnerFilter::User(user) => tx.execute(
            &sql,
            params![
                handoff_id.as_bytes(),
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                user,
            ],
        )?,
        _ => tx.execute(
            &sql,
            params![
                handoff_id.as_bytes(),
                workspace_id.as_bytes(),
                project_id.as_bytes(),
            ],
        )?,
    };
    if changed > 0 {
        audit(
            &tx,
            "cancel_handoff",
            Some(workspace_id.as_bytes()),
            Some(project_id.as_bytes()),
            None,
            None,
            now,
        )?;
    }
    tx.commit()?;
    Ok(changed > 0)
}

// ---------------------------------------------------------------------------
// Cross-project agent messages (inbox/queue). See docs/agent-messaging.md and
// V64__agent_messages.sql. Modeled on the handoff claim-once discipline above.
// ---------------------------------------------------------------------------

/// Store-boundary bound for a message field (the last gate; MCP and web
/// callers scrub and cap the body at 8 000 characters first). 32 KiB holds
/// 8 000 characters even at UTF-8's four-bytes-per-character worst case, so a
/// message inside the published character budget is never silently truncated
/// here, as it was when this reused the 16 KiB handoff budget (#2241). The
/// handoff budget stays 16 KiB.
const MESSAGE_FIELD_MAX_BYTES: usize = 32 * 1024;
/// Store-boundary bound for `evidence` (the last gate; MCP and web callers
/// scrub and cap evidence at 1 000 characters first). 4 KiB holds 1 000
/// characters at UTF-8's four-byte worst case plus margin for the MCP tool's
/// character-cap notice, so valid evidence is never silently truncated here
/// (#2283).
const MESSAGE_EVIDENCE_MAX_BYTES: usize = 4 * 1024;

/// Maximum pending messages one recipient project may hold. A full inbox
/// rejects new sends, so a hostile or buggy sender cannot flood a recipient's
/// context or exhaust its storage (context-flood / DoS guard).
pub const MAX_PENDING_INBOX_MESSAGES: u64 = 256;

fn bound_message_field(value: &str) -> String {
    ai_memory_core::truncate_utf8_bytes(value, MESSAGE_FIELD_MAX_BYTES)
}

fn bound_message_evidence(value: &str) -> String {
    ai_memory_core::truncate_utf8_bytes(value, MESSAGE_EVIDENCE_MAX_BYTES)
}

/// Read one message row into the materialized view. Column order must match the
/// SELECTs in this module and in [`crate::reader`].
pub(crate) fn row_to_agent_message(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<StoreResult<ai_memory_core::AgentMessage>> {
    use ai_memory_core::{AgentMessage, MessageNature, MessageOrigin, MessageState};
    let id_bytes: Vec<u8> = row.get(0)?;
    let from_ws: Vec<u8> = row.get(1)?;
    let from_pj: Vec<u8> = row.get(2)?;
    let from_agent: String = row.get(3)?;
    let from_owner_user: Option<String> = row.get(4)?;
    let to_ws: Vec<u8> = row.get(5)?;
    let to_pj: Vec<u8> = row.get(6)?;
    let subject: Option<String> = row.get(7)?;
    let body: String = row.get(8)?;
    let state: String = row.get(9)?;
    let created_us: i64 = row.get(10)?;
    let claimed_at_us: Option<i64> = row.get(11)?;
    let nature: Option<String> = row.get(12)?;
    let evidence: Option<String> = row.get(13)?;
    Ok((|| {
        Ok(AgentMessage {
            id: MessageId::from_slice(&id_bytes)?,
            to_workspace_id: WorkspaceId::from_slice(&to_ws)?,
            to_project_id: ProjectId::from_slice(&to_pj)?,
            to_agent: row
                .get::<_, Option<String>>(14)?
                .map(|s| AgentKind::from_wire(&s)),
            origin: MessageOrigin {
                from_workspace_id: WorkspaceId::from_slice(&from_ws)?,
                from_project_id: ProjectId::from_slice(&from_pj)?,
                from_agent: AgentKind::from_wire(&from_agent),
                from_owner_user,
            },
            subject,
            body,
            nature: nature
                .as_deref()
                .unwrap_or("unknown")
                .parse::<MessageNature>()
                .map_err(StoreError::from)?,
            evidence,
            state: state.parse::<MessageState>().map_err(StoreError::from)?,
            created_at: jiff::Timestamp::from_microsecond(created_us).map_err(|e| {
                StoreError::Memory(ai_memory_core::MemoryError::MalformedRecord(format!(
                    "bad created_at: {e}"
                )))
            })?,
            claimed_at: claimed_at_us
                .map(jiff::Timestamp::from_microsecond)
                .transpose()
                .map_err(|e| {
                    StoreError::Memory(ai_memory_core::MemoryError::MalformedRecord(format!(
                        "bad claimed_at: {e}"
                    )))
                })?,
        })
    })())
}

/// The stable column list backing [`row_to_agent_message`].
pub(crate) const MESSAGE_COLUMNS: &str = "id, from_workspace_id, from_project_id, from_agent, \
     from_owner_user, to_workspace_id, to_project_id, subject, body, state, created_at, claimed_at, \
     nature, evidence, to_agent";

/// Send a message into a recipient project's inbox.
///
/// Fails closed with [`StoreError::InvalidState`] when the recipient inbox is
/// already at [`MAX_PENDING_INBOX_MESSAGES`] pending or held messages — the
/// caller surfaces this as a full-inbox rejection rather than flooding the
/// recipient.
pub fn insert_message(conn: &mut Connection, m: &NewAgentMessage) -> StoreResult<MessageId> {
    validate_identity_storage_key(m.from_owner_user.as_deref(), "message sender")?;
    if m.nature == ai_memory_core::MessageNature::Measured
        && m.evidence
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
    {
        return Err(StoreError::InvalidState(
            "evidence_required: measured messages require non-empty evidence".into(),
        ));
    }
    let tx = conn.transaction()?;
    // Backpressure: bound the recipient's pending depth. A message held for
    // editing counts too, because saving or discarding the edit always returns
    // it to `pending`. Claim paths and notice counts keep selecting `pending`
    // only, so counting it here never makes held mail claimable. Counting
    // inside the transaction (single-writer actor) makes the check-then-insert
    // atomic.
    let pending: i64 = tx.query_row(
        "SELECT COUNT(*) FROM agent_messages \
         WHERE to_workspace_id = ?1 AND to_project_id = ?2 AND state IN ('pending', 'editing')",
        params![m.to_workspace_id.as_bytes(), m.to_project_id.as_bytes()],
        |row| row.get(0),
    )?;
    if pending as u64 >= MAX_PENDING_INBOX_MESSAGES {
        return Err(StoreError::InvalidState(format!(
            "recipient inbox is full ({MAX_PENDING_INBOX_MESSAGES} pending or held messages); \
             the recipient must pop or finish editing, or the sender cancel, before more can be sent"
        )));
    }
    let id = MessageId::new();
    let now = Timestamp::now().as_microsecond();
    // Store-boundary bound (defense in depth): MCP callers already scrub and cap,
    // but the store is the last gate before durable persistence.
    let subject = m.subject.as_deref().map(bound_message_field);
    let body = bound_message_field(&m.body);
    let evidence = m.evidence.as_deref().map(bound_message_evidence);
    let from_session: Option<&[u8]> = m.from_session_id.as_ref().map(|s| &s.as_bytes()[..]);
    tx.execute(
        "INSERT INTO agent_messages ( \
             id, from_workspace_id, from_project_id, from_agent, from_session_id, \
             from_owner_user, to_workspace_id, to_project_id, subject, body, state, created_at, \
             nature, evidence, to_agent \
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', ?11, ?12, ?13, ?14)",
        params![
            id.as_bytes(),
            m.from_workspace_id.as_bytes(),
            m.from_project_id.as_bytes(),
            m.from_agent.as_str(),
            from_session,
            m.from_owner_user.as_deref(),
            m.to_workspace_id.as_bytes(),
            m.to_project_id.as_bytes(),
            subject,
            body,
            now,
            m.nature.as_str(),
            evidence,
            m.to_agent.map(|a| a.as_str()),
        ],
    )?;
    // Audit records the lifecycle event under the recipient scope (the crossing
    // point), authorless like handoffs — the row itself carries sender identity.
    audit(
        &tx,
        "send_message",
        Some(m.to_workspace_id.as_bytes()),
        Some(m.to_project_id.as_bytes()),
        None,
        None,
        now,
    )?;
    tx.commit()?;
    Ok(id)
}

/// Pop (claim exactly once) a message from a recipient project's inbox.
///
/// With `specific_id`, pops that message; otherwise the oldest pending one.
/// Returns `None` when nothing matched or another session claimed it first.
/// Mirrors [`accept_handoff_in_transaction`]'s two `state='pending'` guards.
pub fn pop_message(
    conn: &mut Connection,
    claim: &MessageClaim,
    specific_id: Option<MessageId>,
) -> StoreResult<Option<ai_memory_core::AgentMessage>> {
    let tx = conn.transaction()?;
    let popped = pop_message_in_transaction(&tx, claim, specific_id)?;
    tx.commit()?;
    Ok(popped)
}

pub(crate) fn pop_message_in_transaction(
    tx: &Transaction<'_>,
    claim: &MessageClaim,
    specific_id: Option<MessageId>,
) -> StoreResult<Option<ai_memory_core::AgentMessage>> {
    validate_identity_storage_key(claim.claiming_user.as_deref(), "message recipient")?;
    // Choose the target: an explicit id, or the oldest pending in this inbox.
    let target: Option<MessageId> = match specific_id {
        Some(id) => Some(id),
        None => tx
            .query_row(
                "SELECT id FROM agent_messages \
                 WHERE to_workspace_id = ?1 AND to_project_id = ?2 AND state = 'pending' \
                   AND (to_agent IS NULL OR to_agent = ?3) \
                 ORDER BY created_at ASC LIMIT 1",
                params![
                    claim.workspace_id.as_bytes(),
                    claim.project_id.as_bytes(),
                    claim.claiming_agent.as_str()
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?
            .map(|b| MessageId::from_slice(&b))
            .transpose()?,
    };
    let Some(target) = target else {
        return Ok(None);
    };
    // Guard 1: metadata lookup, scoped to the recipient coordinate. A message
    // addressed to another project (or already popped/cancelled) is invisible.
    let exists: bool = tx
        .query_row(
            "SELECT 1 FROM agent_messages \
             WHERE id = ?1 AND to_workspace_id = ?2 AND to_project_id = ?3 AND state = 'pending' \
               AND (to_agent IS NULL OR to_agent = ?4)",
            params![
                target.as_bytes(),
                claim.workspace_id.as_bytes(),
                claim.project_id.as_bytes(),
                claim.claiming_agent.as_str(),
            ],
            |_| Ok(true),
        )
        .optional()?
        .is_some();
    if !exists {
        return Ok(None);
    }
    // Guard 2: atomic compare-and-set. Only one racing session flips
    // 'pending' -> 'claimed'; a loser changes 0 rows and gets nothing.
    let now = Timestamp::now().as_microsecond();
    let session: Option<&[u8]> = claim.claiming_session.as_ref().map(|s| &s.as_bytes()[..]);
    let changed = tx.execute(
        "UPDATE agent_messages SET state = 'claimed', claimed_at = ?1, \
             claimed_by_session = ?2, claimed_by_agent = ?3, claimed_by_user = ?4 \
         WHERE id = ?5 AND to_workspace_id = ?6 AND to_project_id = ?7 AND state = 'pending' \
           AND (to_agent IS NULL OR to_agent = ?3)",
        params![
            now,
            session,
            claim.claiming_agent.as_str(),
            claim.claiming_user.as_deref(),
            target.as_bytes(),
            claim.workspace_id.as_bytes(),
            claim.project_id.as_bytes(),
        ],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    audit(
        tx,
        "pop_message",
        Some(claim.workspace_id.as_bytes()),
        Some(claim.project_id.as_bytes()),
        None,
        None,
        now,
    )?;
    let sql = format!(
        "SELECT {MESSAGE_COLUMNS} FROM agent_messages \
         WHERE id = ?1 AND to_workspace_id = ?2 AND to_project_id = ?3"
    );
    let message = tx
        .query_row(
            &sql,
            params![
                target.as_bytes(),
                claim.workspace_id.as_bytes(),
                claim.project_id.as_bytes()
            ],
            row_to_agent_message,
        )
        .optional()?
        .transpose()?;
    Ok(message)
}

/// Cancel (retract) pending outbox messages a project has sent. With
/// `specific_id`, cancels just that one; otherwise every still-pending message
/// this project sent. Scoped to the SENDER coordinate, so a project can only
/// retract its own mail. Returns the number of messages cancelled.
pub fn cancel_messages(
    conn: &mut Connection,
    from_workspace_id: &WorkspaceId,
    from_project_id: &ProjectId,
    specific_id: Option<MessageId>,
) -> StoreResult<u64> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let changed = match specific_id {
        Some(id) => tx.execute(
            "UPDATE agent_messages SET state = 'cancelled' \
             WHERE id = ?1 AND from_workspace_id = ?2 AND from_project_id = ?3 \
               AND state = 'pending'",
            params![
                id.as_bytes(),
                from_workspace_id.as_bytes(),
                from_project_id.as_bytes()
            ],
        )?,
        None => tx.execute(
            "UPDATE agent_messages SET state = 'cancelled' \
             WHERE from_workspace_id = ?1 AND from_project_id = ?2 AND state = 'pending'",
            params![from_workspace_id.as_bytes(), from_project_id.as_bytes()],
        )?,
    };
    if changed > 0 {
        audit(
            &tx,
            "cancel_message",
            Some(from_workspace_id.as_bytes()),
            Some(from_project_id.as_bytes()),
            None,
            None,
            now,
        )?;
    }
    tx.commit()?;
    Ok(changed as u64)
}

/// Take a pending message out of its recipient's queue so it can be edited.
///
/// `pending` becomes `editing` in one guarded `UPDATE` scoped to the recipient
/// coordinate, so a message that another session already popped, a foreign
/// project's message and an unknown id all change nothing and return `None`.
/// While the row is `editing` no claim path can select it. The returned row is
/// the content to edit.
pub fn begin_message_edit(
    conn: &mut Connection,
    to_workspace_id: &WorkspaceId,
    to_project_id: &ProjectId,
    id: MessageId,
) -> StoreResult<Option<ai_memory_core::AgentMessage>> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let changed = tx.execute(
        "UPDATE agent_messages SET state = 'editing' \
         WHERE id = ?1 AND to_workspace_id = ?2 AND to_project_id = ?3 \
           AND state = 'pending'",
        params![
            id.as_bytes(),
            to_workspace_id.as_bytes(),
            to_project_id.as_bytes()
        ],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    let message = tx.query_row(
        &format!("SELECT {MESSAGE_COLUMNS} FROM agent_messages WHERE id = ?1"),
        params![id.as_bytes()],
        row_to_agent_message,
    )??;
    audit(
        &tx,
        "edit_message_begin",
        Some(to_workspace_id.as_bytes()),
        Some(to_project_id.as_bytes()),
        None,
        None,
        now,
    )?;
    tx.commit()?;
    Ok(Some(message))
}

/// Put an `editing` message back in the queue, optionally with new text.
///
/// With `replacement` the subject and body are replaced (bounded like a new
/// message) and `edited_at` is stamped; without it the message returns
/// unchanged. The `UPDATE` only matches a row still in `editing` inside the
/// recipient coordinate, so a message that was already released, collected or
/// belongs to another project is left alone and `false` is returned. The
/// message keeps its `created_at`, so it returns to its original place.
pub fn finish_message_edit(
    conn: &mut Connection,
    to_workspace_id: &WorkspaceId,
    to_project_id: &ProjectId,
    id: MessageId,
    replacement: Option<(Option<&str>, &str)>,
) -> StoreResult<bool> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let changed = match replacement {
        Some((subject, body)) => tx.execute(
            "UPDATE agent_messages \
             SET state = 'pending', subject = ?4, body = ?5, edited_at = ?6 \
             WHERE id = ?1 AND to_workspace_id = ?2 AND to_project_id = ?3 \
               AND state = 'editing'",
            params![
                id.as_bytes(),
                to_workspace_id.as_bytes(),
                to_project_id.as_bytes(),
                subject.map(bound_message_field),
                bound_message_field(body),
                now,
            ],
        )?,
        None => tx.execute(
            "UPDATE agent_messages SET state = 'pending' \
             WHERE id = ?1 AND to_workspace_id = ?2 AND to_project_id = ?3 \
               AND state = 'editing'",
            params![
                id.as_bytes(),
                to_workspace_id.as_bytes(),
                to_project_id.as_bytes()
            ],
        )?,
    };
    if changed > 0 {
        audit(
            &tx,
            if replacement.is_some() {
                "edit_message_save"
            } else {
                "edit_message_release"
            },
            Some(to_workspace_id.as_bytes()),
            Some(to_project_id.as_bytes()),
            None,
            None,
            now,
        )?;
    }
    tx.commit()?;
    Ok(changed > 0)
}

fn observation_kind_as_str(kind: ObservationKind) -> &'static str {
    kind.as_str()
}

fn audit(
    tx: &rusqlite::Transaction<'_>,
    op: &str,
    workspace_id: Option<&[u8; 16]>,
    project_id: Option<&[u8; 16]>,
    page_id: Option<&[u8; 16]>,
    author_id: Option<&[u8; 16]>,
    at: i64,
) -> StoreResult<()> {
    audit_with_detail(
        tx,
        op,
        workspace_id,
        project_id,
        page_id,
        author_id,
        at,
        "{}",
    )
}

/// `audit`, but with a caller-supplied JSON `detail` payload. Exists so a
/// destructive batch can record what it did (e.g. the observation prune's
/// deleted-row count) instead of leaving a gap only inferable from timestamps.
#[allow(clippy::too_many_arguments)]
fn audit_with_detail(
    tx: &rusqlite::Transaction<'_>,
    op: &str,
    workspace_id: Option<&[u8; 16]>,
    project_id: Option<&[u8; 16]>,
    page_id: Option<&[u8; 16]>,
    author_id: Option<&[u8; 16]>,
    at: i64,
    detail: &str,
) -> StoreResult<()> {
    tx.execute(
        "INSERT INTO audit_log (at, op, workspace_id, project_id, page_id, author_id, detail) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            at,
            op,
            workspace_id.map(|b| &b[..]),
            project_id.map(|b| &b[..]),
            page_id.map(|b| &b[..]),
            author_id.map(|b| &b[..]),
            detail,
        ],
    )?;
    Ok(())
}

/// Retro-fit sessions + observations to per-cwd projects and graveyard
/// any `is_latest=1` pages (which are mash-ups across the old single-project
/// bucket). Executes atomically in one transaction.
///
/// `plan` contains `(session_id, new_project_id)` pairs. Sessions not in
/// the plan are left untouched. Pages are graveyarded unconditionally so a
/// fresh consolidation can regenerate clean per-project pages.
pub fn reorg_sessions(
    conn: &mut Connection,
    workspace_id: &WorkspaceId,
    plan: &[(SessionId, ProjectId)],
) -> StoreResult<ReorgSummary> {
    if plan.is_empty() {
        return Ok(ReorgSummary::default());
    }
    let tx = conn.transaction()?;
    let mut sessions_moved = 0usize;
    let mut observations_updated = 0usize;
    for (session_id, new_project_id) in plan {
        let rows = tx.execute(
            "UPDATE sessions
             SET project_id = ?1
             WHERE id = ?2 AND workspace_id = ?3 AND project_id != ?1",
            params![
                new_project_id.as_bytes(),
                session_id.as_bytes(),
                workspace_id.as_bytes()
            ],
        )?;
        sessions_moved += rows;
        // A claim is keyed to the session's project: left behind, it would
        // cascade away with that project once it is empty, and a session the
        // abandoned-session sweep parked would become reviewable again.
        tx.execute(
            "UPDATE auto_improve_scheduler_claims SET project_id = ?1 \
             WHERE session_id = ?2 AND workspace_id = ?3",
            params![
                new_project_id.as_bytes(),
                session_id.as_bytes(),
                workspace_id.as_bytes()
            ],
        )?;
        // Update observations whose session_id matches, keeping project_id
        // in sync with the session row we just moved.
        let obs_rows = tx.execute(
            "UPDATE observations SET project_id = ?1 WHERE session_id = ?2 AND workspace_id = ?3",
            params![
                new_project_id.as_bytes(),
                session_id.as_bytes(),
                workspace_id.as_bytes()
            ],
        )?;
        observations_updated += obs_rows;
    }
    // Graveyard only this workspace's latest pages; sibling workspaces may
    // have already-consolidated pages that must remain current. Both
    // grains close at one shared instant (issue #656).
    let retire_at = Timestamp::now().as_microsecond();
    tx.execute(
        "UPDATE entity_page_links SET superseded_at = ?2 \
         WHERE superseded_at IS NULL AND page_id IN ( \
             SELECT id FROM pages WHERE workspace_id = ?1 AND is_latest = 1)",
        params![workspace_id.as_bytes(), retire_at],
    )?;
    let pages_graveyarded: usize = tx.execute(
        "UPDATE pages SET is_latest = 0, valid_to = ?2 \
         WHERE workspace_id = ?1 AND is_latest = 1",
        params![workspace_id.as_bytes(), retire_at],
    )?;
    tx.commit()?;
    Ok(ReorgSummary {
        sessions_moved,
        observations_updated,
        pages_graveyarded,
    })
}

fn validate_project_rename<'a>(current_name: &str, new_name: &'a str) -> StoreResult<&'a str> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return Err(StoreError::InvalidProjectName(
            "project name must not be empty or all whitespace".into(),
        ));
    }
    if trimmed.contains('/') {
        return Err(StoreError::InvalidProjectName(
            "project name must not contain '/' (it appears in URL paths)".into(),
        ));
    }
    if ai_memory_core::profile::is_profile_project(trimmed) {
        return Err(StoreError::InvalidProjectName(format!(
            "{trimmed} is reserved for the cross-project profile"
        )));
    }
    if ai_memory_core::profile::is_profile_project(current_name) {
        return Err(StoreError::InvalidProjectName(
            "a cross-project profile project cannot be renamed".into(),
        ));
    }
    Ok(trimmed)
}

fn rename_project_in_tx(
    tx: &rusqlite::Transaction<'_>,
    workspace_id: &WorkspaceId,
    project_id: &ProjectId,
    current_name: Option<&str>,
    new_name: &str,
    author_id: Option<ai_memory_core::UserId>,
    audit_op: &str,
) -> StoreResult<()> {
    let current = match current_name {
        Some(current) => current.to_owned(),
        None => tx
            .query_row(
                "SELECT name FROM projects WHERE id = ?1 AND workspace_id = ?2",
                params![project_id.as_bytes(), workspace_id.as_bytes()],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| {
                StoreError::NotFound(format!(
                    "project id {project_id} no longer exists in workspace {workspace_id} \
                     (race with concurrent purge or delete)"
                ))
            })?,
    };
    let trimmed = validate_project_rename(&current, new_name)?;
    let rows = tx.execute(
        "UPDATE projects SET name = ?1 WHERE id = ?2 AND workspace_id = ?3",
        params![trimmed, project_id.as_bytes(), workspace_id.as_bytes()],
    );
    match rows {
        Ok(0) => Err(StoreError::NotFound(format!(
            "project id {project_id} no longer exists in workspace {workspace_id} \
             (race with concurrent purge or delete)"
        ))),
        Ok(_) => {
            // Scoped links resolve by the literal name, which changes here
            // without changing any page IDs. Use the same scope for legacy
            // NULL-workspace global links as for newly written global links.
            tx.execute(
                "UPDATE links SET to_page_id = ( \
                    SELECT target.id FROM pages target \
                    WHERE target.workspace_id = ?1 AND target.project_id = ?2 \
                      AND target.path = links.to_path AND target.is_latest = 1 \
                      AND links.to_project = ?4 \
                 ) \
                 WHERE to_project IN (?3, ?4) \
                   AND COALESCE(to_workspace, CASE WHEN to_project = ?5 THEN ?6 ELSE ( \
                       SELECT source_ws.name FROM pages source_page \
                       JOIN workspaces source_ws ON source_ws.id = source_page.workspace_id \
                       WHERE source_page.id = links.from_page_id \
                   ) END) = (SELECT name FROM workspaces WHERE id = ?1)",
                params![
                    workspace_id.as_bytes(),
                    project_id.as_bytes(),
                    current,
                    trimmed,
                    ai_memory_core::GLOBAL_SCOPE_PROJECT,
                    ai_memory_core::DEFAULT_WORKSPACE_NAME,
                ],
            )?;
            let detail = serde_json::json!({ "from": current, "to": trimmed }).to_string();
            audit_with_detail(
                tx,
                audit_op,
                Some(workspace_id.as_bytes()),
                Some(project_id.as_bytes()),
                None,
                author_id.as_ref().map(ai_memory_core::UserId::as_bytes),
                Timestamp::now().as_microsecond(),
                &detail,
            )
        }
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
                || error.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            Err(StoreError::ProjectNameTaken(trimmed.to_owned()))
        }
        Err(error) => Err(StoreError::Sqlite(error)),
    }
}

/// Rename a project within its workspace.
///
/// Pages, sessions, observations, and handoffs remain associated with the
/// same `project_id`. Re-resolve links that name either coordinate so the
/// derived graph matches the unchanged Markdown after a clean reindex.
///
/// # Errors
/// - [`StoreError::InvalidProjectName`] when `new_name` is empty,
///   contains a `/` character, or is all whitespace.
/// - [`StoreError::ProjectNameTaken`] when a project with `new_name`
///   already exists in the same workspace.
/// - [`StoreError::Sqlite`] on any other SQL failure.
pub fn rename_project(
    conn: &mut Connection,
    workspace_id: &WorkspaceId,
    project_id: &ProjectId,
    new_name: &str,
    author_id: Option<ai_memory_core::UserId>,
) -> StoreResult<()> {
    let tx = conn.transaction()?;
    rename_project_in_tx(
        &tx,
        workspace_id,
        project_id,
        None,
        new_name,
        author_id,
        "rename_project",
    )?;
    tx.commit()?;
    Ok(())
}

/// What [`adopt_project_identity`] changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptedProjectIdentity {
    /// The project that now carries the repository identity, under its
    /// final name.
    pub project: String,
    /// That project's name before the move.
    pub previous: String,
    /// The emptied project's name afterwards.
    pub archived: String,
    /// The repository identity that moved.
    pub identity: String,
}

/// Move the repository identity of the empty project `from` onto `into`, the
/// project that holds the checkout's sessions (#1993).
///
/// A checkout captured before it had a git remote keeps its sessions in a
/// project named after the folder, while the remote, once added, gets its own
/// project. Renaming alone leaves the identity on the remote project, so
/// identity-based resolution keeps routing new work there. This moves the
/// identity and its derived name keys, gives `into` the remote-derived name,
/// and renames `from` to `archive_name` (default `<name>-split-<YYYYMMDD>`)
/// when it held that name. Nothing is deleted. It is idempotent once applied.
///
/// # Errors
/// - [`StoreError::NotFound`] when either project is missing from the
///   workspace.
/// - [`StoreError::InvalidState`] when the two are the same project, `from`
///   carries no identity, `into` already carries a different one, `from`
///   holds sessions or pages, or a managed run is live in `from`.
/// - [`StoreError::ProjectNameTaken`] / [`StoreError::InvalidProjectName`]
///   from the renames.
pub fn adopt_project_identity(
    conn: &mut Connection,
    workspace_id: &WorkspaceId,
    into: &ProjectId,
    from: &ProjectId,
    archive_name: Option<&str>,
    author_id: Option<ai_memory_core::UserId>,
) -> StoreResult<AdoptedProjectIdentity> {
    if into == from {
        return Err(StoreError::InvalidState(
            "a project cannot adopt its own identity".into(),
        ));
    }
    let tx = conn.transaction()?;
    let load = |id: &ProjectId| -> StoreResult<[String; 5]> {
        tx.query_row(
            "SELECT name, identity, identity_source, canonical_name, legacy_name \
             FROM projects WHERE id = ?1 AND workspace_id = ?2",
            params![id.as_bytes(), workspace_id.as_bytes()],
            |row| {
                Ok([
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ])
            },
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::NotFound(format!(
                "project id {id} is not in workspace {workspace_id}"
            ))
        })
    };
    let [into_name, into_identity, ..] = load(into)?;
    let [from_name, identity, source, canonical, legacy] = load(from)?;
    let count = |sql: &str| -> StoreResult<i64> {
        Ok(tx.query_row(sql, [from.as_bytes()], |row| row.get(0))?)
    };
    if count("SELECT COUNT(*) FROM sessions WHERE project_id = ?1")? > 0
        || count("SELECT COUNT(*) FROM pages WHERE project_id = ?1")? > 0
    {
        return Err(StoreError::InvalidState(format!(
            "project '{from_name}' holds its own sessions or pages; compare the two projects \
             before merging them"
        )));
    }
    if identity.is_empty() {
        if into_identity.is_empty() {
            return Err(StoreError::InvalidState(format!(
                "project '{from_name}' has no repository identity to move"
            )));
        }
        // Already applied: the empty project gave its identity away earlier.
        return Ok(AdoptedProjectIdentity {
            previous: into_name.clone(),
            project: into_name,
            archived: from_name,
            identity: into_identity,
        });
    }
    if !into_identity.is_empty() && into_identity != identity {
        return Err(StoreError::InvalidState(format!(
            "project '{into_name}' already belongs to repository {into_identity}"
        )));
    }
    if count(
        "SELECT COUNT(*) FROM managed_runs r JOIN workstreams w ON w.id = r.workstream_id \
         WHERE w.project_id = ?1 AND r.state = 'active'",
    )? > 0
    {
        return Err(StoreError::InvalidState(format!(
            "a managed run is still active in project '{from_name}'; let it finish first"
        )));
    }
    let target = if canonical.is_empty() {
        from_name.clone()
    } else {
        canonical.clone()
    };
    // The identity index is unique per workspace: clear it on `from` before
    // `into` takes it.
    tx.execute(
        "UPDATE projects SET identity = '', identity_source = '', canonical_name = '', \
         legacy_name = '' WHERE id = ?1",
        [from.as_bytes()],
    )?;
    let archived = if from_name == target {
        let archive = archive_name.map_or_else(
            || {
                format!(
                    "{from_name}-split-{}",
                    jiff::Zoned::now().strftime("%Y%m%d")
                )
            },
            |name| name.trim().to_owned(),
        );
        rename_project_in_tx(
            &tx,
            workspace_id,
            from,
            Some(&from_name),
            &archive,
            author_id,
            "adopt_project_identity",
        )?;
        archive
    } else {
        from_name
    };
    if into_name != target {
        rename_project_in_tx(
            &tx,
            workspace_id,
            into,
            Some(&into_name),
            &target,
            author_id,
            "adopt_project_identity",
        )?;
    }
    tx.execute(
        "UPDATE projects SET identity = ?1, identity_source = ?2, canonical_name = ?3, \
         legacy_name = ?4 WHERE id = ?5",
        params![identity, source, canonical, legacy, into.as_bytes()],
    )?;
    let detail = serde_json::json!({
        "identity": identity,
        "into": target,
        "from": archived,
    })
    .to_string();
    audit_with_detail(
        &tx,
        "adopt_project_identity",
        Some(workspace_id.as_bytes()),
        Some(into.as_bytes()),
        None,
        author_id.as_ref().map(ai_memory_core::UserId::as_bytes),
        Timestamp::now().as_microsecond(),
        &detail,
    )?;
    tx.commit()?;
    Ok(AdoptedProjectIdentity {
        project: target,
        previous: into_name,
        archived,
        identity,
    })
}

/// Record a successfully-applied wiki-structure migration.
///
/// Uses `INSERT OR IGNORE` so re-running the same name is a no-op
/// (idempotent by design — the runner already skips known names, but
/// this guards against any concurrent writes).
pub fn insert_wiki_migration(
    conn: &mut Connection,
    name: &str,
    applied_at: i64,
) -> StoreResult<()> {
    conn.execute(
        "INSERT OR IGNORE INTO wiki_migrations (name, applied_at) VALUES (?1, ?2)",
        params![name, applied_at],
    )?;
    Ok(())
}

/// Whether a destructive scope operation should reclaim the freed bytes
/// afterwards. Shared by [`purge_session`], [`purge_project`] and
/// [`delete_workspace`] so the family makes one promise, not three.
///
/// A purge is a logical delete: the rows are gone and nothing can reach them
/// through the API or through search, but their bytes remain in free pages of
/// the database file until the file is rewritten — exactly as for any other
/// SQLite delete.
///
/// [`Compaction::Reclaim`] additionally rebuilds the affected FTS5 indexes
/// (the tokens survive an ordinary delete inside the index segments) and runs
/// `VACUUM`, after the deletion has committed.
///
/// # Cost and limits
///
/// `VACUUM` rewrites the entire database and needs free disk space of roughly
/// the database's own size. On a multi-gigabyte store this is minutes, not
/// milliseconds, so it is opt-in rather than the default.
///
/// It also does **not** make the content forensically unrecoverable. The wiki
/// git repository keeps page text in its objects and commit messages, and any
/// backup taken before the purge still contains it. Reclaiming bytes from the
/// live SQLite file is worth doing on its own terms; it is not a guarantee of
/// erasure everywhere, and must not be described as one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compaction {
    /// Leave the freed pages alone. The default, and what #387 promises.
    Skip,
    /// Rebuild the affected FTS indexes and `VACUUM` after committing.
    Reclaim,
}

/// What [`purge_project`] does once it has finished counting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurgeMode {
    /// Run the delete for real and commit it.
    Commit,
    /// Stop right after the counts and roll the (read-only, so far)
    /// transaction back. No `DELETE`, no cascade, no tombstone insert, no
    /// audit row — the whole point is to never pay for a real purge's cost
    /// just to undo it: on a project with a lot of rows, running and then
    /// rolling back the actual `DELETE FROM projects` cascade would hold the
    /// single writer actor (invariant #2) for as long as a real purge does,
    /// and every hook capture queued behind it pays for that with a 429 or a
    /// dropped observation. A preview only ever issues `SELECT`s.
    Preview,
}

/// Every FTS5 index in the schema, which is what [`reclaim_freed_pages`]
/// rebuilds.
///
/// Named here rather than spelled inside the SQL so the "every" is checkable:
/// `reclaim_rebuilds_every_fts_index_in_the_schema` compares this list against
/// `sqlite_master` and fails when a new index is added without a decision
/// being made about it. A list inside a string literal cannot be compared to
/// anything, and the failure mode of getting it wrong is silent — text stays
/// searchable after an operator asked for it to be reclaimed.
const ALL_FTS_INDEXES: &[&str] = &[
    "observations_cjk_fts",
    "observations_fts",
    "pages_cjk_fts",
    "pages_fts",
    "workstream_events_fts",
];

/// Rebuild every FTS5 index, then `VACUUM`. Runs after the caller's
/// transaction has committed: `VACUUM` cannot run inside one, and a rebuild is
/// a whole-index operation we do not want holding the write lock for the
/// duration of a delete.
///
/// All three indexes are rebuilt regardless of which scope was deleted. They
/// are `content=`-backed external-content tables, so an ordinary delete leaves
/// the tokens behind inside the index segments and only a `rebuild` clears
/// them — and a project or workspace delete cascades `workstream_events` just
/// as it does `pages` and `observations`. Rebuilding only the indexes a given
/// caller "should" have touched is exactly the reasoning that leaves text
/// searchable after a purge, and the cost is dominated by the `VACUUM` that
/// follows in every case. A `rebuild` is idempotent, so the extra work is a
/// no-op for a scope that deleted nothing from that table.
pub(crate) fn reclaim_freed_pages(conn: &Connection) -> StoreResult<()> {
    let mut batch = String::new();
    for index in ALL_FTS_INDEXES {
        // Compile-time constants, never caller input; FTS5 has no
        // bind-parameter form for the rebuild statement.
        batch.push_str(&format!("INSERT INTO {index}({index}) VALUES('rebuild'); "));
    }
    batch.push_str("VACUUM;");
    conn.execute_batch(&batch)?;
    truncate_wal_best_effort(conn, "vacuum");
    Ok(())
}

/// The `(busy, log, checkpointed)` row `PRAGMA wal_checkpoint` returns.
///
/// `busy` is non-zero when a reader kept the checkpoint from finishing. `log`
/// and `checkpointed` are WAL frame counts, and both are `-1` when the
/// database is not in WAL mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WalCheckpoint {
    pub(crate) busy: i64,
    pub(crate) log: i64,
    pub(crate) checkpointed: i64,
}

/// Checkpoint the whole WAL into the database file and truncate it to zero
/// bytes.
///
/// # Errors
/// Propagates the SQL error. A checkpoint that a reader holds back is not an
/// error: it is reported through [`WalCheckpoint::busy`].
pub(crate) fn wal_checkpoint_truncate(conn: &Connection) -> StoreResult<WalCheckpoint> {
    Ok(
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok(WalCheckpoint {
                busy: row.get(0)?,
                log: row.get(1)?,
                checkpointed: row.get(2)?,
            })
        })?,
    )
}

/// Truncate the WAL, and log instead of failing when that cannot be done.
///
/// `VACUUM` rewrites every page through the WAL. SQLite's automatic checkpoint
/// copies those pages back but never shrinks the file, so a `VACUUM` on a
/// multi-gigabyte database leaves a `-wal` as large as the database until the
/// next clean close, and a crash or a `SIGKILL` makes the next start replay it
/// in full. Truncating here, right after the rewrite, is what stops that.
///
/// Best effort and deliberately not retried: the operation this follows has
/// already committed, so a reader that holds the checkpoint back (or a failed
/// checkpoint) must not turn it into an error. `journal_size_limit` and the
/// next checkpoint reclaim the space once the reader is gone.
pub(crate) fn truncate_wal_best_effort(conn: &Connection, after: &'static str) {
    match wal_checkpoint_truncate(conn) {
        Ok(WalCheckpoint { busy: 0, .. }) => {}
        Ok(WalCheckpoint {
            busy,
            log,
            checkpointed,
        }) => tracing::warn!(
            after,
            busy,
            log,
            checkpointed,
            "WAL checkpoint(TRUNCATE) was blocked by an active reader; the -wal file keeps its size until a later checkpoint"
        ),
        Err(error) => tracing::warn!(
            after,
            %error,
            "WAL checkpoint(TRUNCATE) failed; the -wal file keeps its size until a later checkpoint"
        ),
    }
}

/// What one [`compact`] run reclaimed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CompactSummary {
    /// Database size in bytes before the rebuild + `VACUUM`.
    pub bytes_before: u64,
    /// Database size in bytes afterwards.
    pub bytes_after: u64,
}

impl CompactSummary {
    /// Bytes returned to the filesystem. Saturating: a `VACUUM` can leave the
    /// file marginally larger when defragmentation costs more than the free
    /// pages it released, and that is a zero, not a negative.
    #[must_use]
    pub fn bytes_reclaimed(&self) -> u64 {
        self.bytes_before.saturating_sub(self.bytes_after)
    }
}

/// Reclaim free pages on demand, deleting nothing.
///
/// Same operation the destructive commands offer as `--compact`, reachable
/// without first deleting something. Until this existed, an operator whose
/// database had accumulated free pages — a large forget-sweep, a retention
/// pass, months of superseded page versions — had no way to return the space
/// except by purging data they wanted to keep.
///
/// # Cost
///
/// `VACUUM` takes an exclusive lock and rewrites the whole file, so every
/// write blocks for the duration and it needs free disk space of roughly the
/// database's own size. Read [`crate::reader::StorageStatus::reclaimable_bytes`]
/// first and run this when it is worth the stall — not on a blind schedule.
///
/// # Errors
/// Propagates the SQL error from the rebuild or the `VACUUM`.
pub fn compact(conn: &mut Connection) -> StoreResult<CompactSummary> {
    let bytes_before = database_bytes(conn)?;
    reclaim_freed_pages(conn)?;
    let bytes_after = database_bytes(conn)?;
    Ok(CompactSummary {
        bytes_before,
        bytes_after,
    })
}

/// Refresh SQLite planner statistics for any table whose row count grew or
/// shrank substantially since its last analysis (`#2706`).
///
/// `0x10002` checks root-page size changes across every table (including tables
/// only queried by `ReaderPool`, never by the writer connection), while
/// `analysis_limit = 400` bounds each triggered table sample to milliseconds.
///
/// # Errors
/// Propagates any SQLite pragma error.
pub fn optimize_planner_stats(conn: &Connection) -> StoreResult<()> {
    conn.pragma_update(None, "analysis_limit", 400)?;
    conn.execute_batch("PRAGMA optimize = 0x10002;")?;
    Ok(())
}

/// `page_count * page_size` — the database's own view of its size, which is
/// what `VACUUM` acts on. Deliberately not the filesystem size: a `-wal`
/// sidecar holds committed pages not yet checkpointed into the main file, so
/// `metadata().len()` would move for reasons compaction has nothing to do with.
pub(crate) fn database_bytes(conn: &Connection) -> StoreResult<u64> {
    let page_count: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    Ok((page_count.max(0) as u64).saturating_mul(page_size.max(0) as u64))
}

/// Rows per `DELETE` statement. Bounded so a 50k-row cleanup does not build
/// one enormous statement, and so a `LIMIT`-less delete never holds a
/// statement journal entry proportional to the whole residue.
const LEDGER_DELETE_CHUNK: usize = 256;

/// SQL selecting the residue #660 left behind: superseded versions of a
/// ledger path that no decay tombstone owns.
///
/// - `is_latest = 0` — only superseded versions; the live row of a ledger is
///   what the next hook append reads, and it is dropped only on request.
/// - `superseded_at IS NULL` — only `decay` writes that column, so this is
///   exactly the set `forget-sweep` cannot reach. Rows a decay tombstone owns
///   are left to the sweep that already handles them.
/// - the path predicate is the shared ledger filename gate, narrowed to the
///   two shapes it accepts. `[0-9]` rather than `?` so a `log-abcd-ef.md`
///   cannot widen the candidate set. The content gate runs in Rust.
///
/// - `length(body)` rides along so the report can state the bytes without
///   reading them; `substr` bounds what the gate sees to
///   [`ai_memory_core::log_ledger::GATE_PREFIX_BYTES`], because these rows
///   carry whole ledger bodies. A prefix too short to decide leaves the row
///   alone rather than deleting it.
const LEDGER_RESIDUE_SQL: &str = "\
SELECT id, workspace_id, project_id, path, length(body), substr(body, 1, ?1) \
  FROM pages \
 WHERE is_latest = 0 \
   AND superseded_at IS NULL \
   AND (path = 'log.md' OR path GLOB 'log-[0-9][0-9][0-9][0-9]-[0-9][0-9].md')";

/// What one [`reclaim_ledger_versions`] run found, and removed unless
/// `dry_run`. The counts are identical either way, so a dry run is a real
/// measurement of what the confirmed run would do.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReclaimLedgerVersionsSummary {
    /// Distinct ledger `(workspace, project, path)` coordinates selected.
    pub ledger_paths: u64,
    /// `pages` rows selected for deletion.
    pub pages_deleted: u64,
    /// Selected live ledger rows.
    pub latest_deleted: u64,
    /// Bytes of page body those rows carried. Logical payload, not freed
    /// bytes: the file only shrinks when `compacted` ran.
    pub bytes_deleted: u64,
    /// Whether the live row of each ledger went too.
    pub dropped_latest: bool,
    /// Database size in bytes before the delete.
    pub bytes_before: u64,
    /// Database size in bytes afterwards.
    pub bytes_after: u64,
    /// Whether the freed bytes were reclaimed (`VACUUM` ran).
    pub compacted: bool,
    /// Whether the run was a dry run and changed nothing.
    pub dry_run: bool,
}

impl ReclaimLedgerVersionsSummary {
    /// Bytes returned to the filesystem. Zero unless `compacted`: a delete
    /// without a `VACUUM` leaves its bytes in free pages, exactly as for any
    /// other SQLite delete.
    #[must_use]
    pub fn bytes_reclaimed(&self) -> u64 {
        if self.compacted {
            self.bytes_before.saturating_sub(self.bytes_after)
        } else {
            0
        }
    }
}

/// Delete the superseded ledger page versions the pre-#660 indexer wrote, and
/// nothing else.
///
/// # Why this exists
///
/// #660 (2.1.1) stopped the indexer from superseding an OKF-conformed ledger
/// on every hook append, because each append rewrote the whole row. The fix
/// stops new rows; the rows already written stay, and nothing removed them:
/// `compact` deletes nothing, `forget-sweep` only hard-deletes the ancestry of
/// decay tombstones (only `decay` writes `superseded_at`), and `reindex` loses
/// the DB-only state an operator is trying to keep. One reported store reached
/// 6,539 versions and 14 GB of ledger rows for 101 live pages.
///
/// Every one of those rows is a byte prefix of the version after it, so
/// deleting them loses nothing the file on disk does not already hold.
///
/// # Scope: a path is a ledger only if its content says so
///
/// The filename gate alone is not enough, and getting it wrong is the
/// expensive direction: a prose page a human named `log-2026-09.md` wears the
/// same shape as the ledger, and deleting its version chain destroys a real
/// page's history (invariant #16 — a divergent write supersedes, it does not
/// destroy). So the shared content gate from
/// [`ai_memory_core::log_ledger`] decides, and it is the same gate the
/// indexer, the OKF migration and the bundle export use. A real page's
/// supersession chain is never a candidate.
///
/// # Derived rows
///
/// Nothing is deleted by hand. `page_embeddings`, `links`,
/// `cross_project_links`, `entity_page_links` and `page_feedback` all carry
/// `ON DELETE CASCADE` from `pages`, and `PRAGMA foreign_keys` is on, so one
/// delete takes the vector, link, entity and feedback rows with it.
///
/// # Why the FTS delete trigger is dropped
///
/// `pages_fts` is an external-content FTS5 table, so dropping the trigger
/// would leave the deleted rows' tokens in the index. Re-issuing them through
/// the trigger is what makes an ordinary delete work — and on these rows it
/// means re-tokenizing tens of gigabytes of ledger body, one row at a time,
/// which is the cost the reporter hit. So the trigger's own SQL is read from
/// `sqlite_master`, dropped for the delete, and re-executed afterwards, and
/// `pages_fts` is rebuilt wholesale. Reading the DDL back rather than
/// restating it keeps this honest if the index's shape ever changes again.
///
/// # `drop_latest`
///
/// Since #660 the indexer skips ledgers, so each ledger's live row is also
/// left over from before the fix. It is kept by default — it is the version
/// the file on disk corresponds to, and dropping it is the operator's call,
/// not this command's.
///
/// # Cost
///
/// The FTS rebuild is a whole-index operation and `VACUUM` (under
/// [`Compaction::Reclaim`]) rewrites the whole file and takes an exclusive
/// lock, exactly as [`compact`] does. `VACUUM` needs free disk of roughly the
/// database's own size.
///
/// # Errors
/// Propagates the SQL error from the scan, the delete, the rebuild or the
/// `VACUUM`. The delete runs in one transaction, so a failure leaves both the
/// rows and the FTS trigger as they were.
pub fn reclaim_ledger_versions(
    conn: &mut Connection,
    dry_run: bool,
    drop_latest: bool,
    compaction: Compaction,
) -> StoreResult<ReclaimLedgerVersionsSummary> {
    let bytes_before = database_bytes(conn)?;

    // Collect first, delete second: the content gate is per-row, and deciding
    // it while deleting would mean re-reading rows a rollback just restored.
    let mut doomed: Vec<PageId> = Vec::new();
    let mut ledger_paths: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut bytes_deleted: u64 = 0;

    {
        let mut stmt = conn.prepare(LEDGER_RESIDUE_SQL)?;
        let mut rows = stmt.query(params![
            ai_memory_core::log_ledger::GATE_PREFIX_BYTES as i64
        ])?;
        while let Some(row) = rows.next()? {
            let body_prefix: String = row.get(5)?;
            if !ai_memory_core::log_ledger::body_opens_with_log_ledger(&body_prefix) {
                continue;
            }
            let id: Vec<u8> = row.get(0)?;
            let workspace: Vec<u8> = row.get(1)?;
            let project: Vec<u8> = row.get(2)?;
            let path: String = row.get(3)?;
            let body_len: i64 = row.get(4)?;
            ledger_paths.insert((
                WorkspaceId::from_slice(&workspace)?.to_string(),
                ProjectId::from_slice(&project)?.to_string(),
                path,
            ));
            bytes_deleted = bytes_deleted.saturating_add(body_len.max(0) as u64);
            doomed.push(PageId::from_slice(&id)?);
        }
    }

    let mut summary = ReclaimLedgerVersionsSummary {
        ledger_paths: ledger_paths.len() as u64,
        pages_deleted: doomed.len() as u64,
        latest_deleted: 0,
        bytes_deleted,
        dropped_latest: false,
        bytes_before,
        bytes_after: bytes_before,
        compacted: false,
        dry_run,
    };

    if drop_latest {
        // The live row of each ledger the gate already approved. Collected by
        // the same gate, so a prose page wearing the ledger name is still
        // untouched.
        let mut stmt = conn.prepare(
            "SELECT id, length(body), substr(body, 1, ?1), workspace_id, project_id, path \
               FROM pages \
              WHERE is_latest = 1 \
                AND (path = 'log.md' OR path GLOB 'log-[0-9][0-9][0-9][0-9]-[0-9][0-9].md')",
        )?;
        let mut rows = stmt.query(params![
            ai_memory_core::log_ledger::GATE_PREFIX_BYTES as i64
        ])?;
        let mut latest: Vec<PageId> = Vec::new();
        while let Some(row) = rows.next()? {
            let body_prefix: String = row.get(2)?;
            if !ai_memory_core::log_ledger::body_opens_with_log_ledger(&body_prefix) {
                continue;
            }
            let id: Vec<u8> = row.get(0)?;
            latest.push(PageId::from_slice(&id)?);
            let workspace: Vec<u8> = row.get(3)?;
            let project: Vec<u8> = row.get(4)?;
            ledger_paths.insert((
                WorkspaceId::from_slice(&workspace)?.to_string(),
                ProjectId::from_slice(&project)?.to_string(),
                row.get(5)?,
            ));
            bytes_deleted = bytes_deleted.saturating_add(row.get::<_, i64>(1)?.max(0) as u64);
        }
        summary.latest_deleted = latest.len() as u64;
        summary.ledger_paths = ledger_paths.len() as u64;
        summary.pages_deleted += summary.latest_deleted;
        summary.bytes_deleted = bytes_deleted;
        summary.dropped_latest = !latest.is_empty();
        doomed.extend(latest);
    }

    if dry_run {
        return Ok(summary);
    }

    if !doomed.is_empty() {
        delete_pages_without_fts_retokenizing(conn, &doomed)?;
    }

    summary.bytes_after = database_bytes(conn)?;
    if compaction == Compaction::Reclaim && !doomed.is_empty() {
        // `VACUUM` cannot run inside a transaction, and it is the whole-file
        // rewrite `compact` already documents the cost of.
        conn.execute_batch("VACUUM;")?;
        truncate_wal_best_effort(conn, "vacuum");
        summary.compacted = true;
        summary.bytes_after = database_bytes(conn)?;
    }
    Ok(summary)
}

/// Delete `ids` from `pages` with the FTS delete trigger stood down, then put
/// the trigger back and rebuild `pages_fts`.
///
/// The trigger's DDL is read from `sqlite_master` rather than restated, so a
/// later change to the index's shape cannot leave this dropping a trigger that
/// no longer matches the one it recreates. The drop, the delete and the
/// re-create share one transaction: a failure rolls back to the original
/// trigger with the rows intact.
fn delete_pages_without_fts_retokenizing(conn: &mut Connection, ids: &[PageId]) -> StoreResult<()> {
    let trigger_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'pages_fts_ad'",
            [],
            |r| r.get(0),
        )
        .ok();

    let tx = conn.transaction()?;

    if let Some(sql) = trigger_sql.as_deref() {
        tx.execute_batch("DROP TRIGGER pages_fts_ad;")?;
        for chunk in ids.chunks(LEDGER_DELETE_CHUNK) {
            let mut del = tx.prepare("DELETE FROM pages WHERE id = ?1")?;
            for id in chunk {
                del.execute(params![id.as_bytes()])?;
            }
        }
        tx.execute_batch(sql)?;
    } else {
        // No trigger to stand down: an ordinary delete already leaves the
        // index consistent, so do not invent a different path for it.
        for chunk in ids.chunks(LEDGER_DELETE_CHUNK) {
            let mut del = tx.prepare("DELETE FROM pages WHERE id = ?1")?;
            for id in chunk {
                del.execute(params![id.as_bytes()])?;
            }
        }
    }

    tx.commit()?;

    // The rows are gone but their tokens are not: an external-content FTS5
    // table keeps them in its segments until a rebuild. One rebuild for the
    // whole index instead of a delete command per row.
    conn.execute_batch("INSERT INTO pages_fts(pages_fts) VALUES('rebuild');")?;
    Ok(())
}

/// What [`purge_session`] removed. All counts are rows actually deleted.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PurgeSessionSummary {
    /// `observations` rows removed.
    pub observations_deleted: u64,
    /// `handoffs` rows removed — only those this session *authored*.
    pub handoffs_deleted: u64,
    /// `pages` rows removed, counting every version the session wrote.
    pub pages_deleted: u64,
    /// `auto_improve_runs` rows removed.
    pub auto_improve_runs_deleted: u64,
    /// On-disk wiki paths whose rows are gone, for the caller to unlink. On a
    /// [`PurgeMode::Preview`] run these are the paths a confirmed purge
    /// *would* remove — nothing was actually deleted, so the caller must not
    /// unlink them.
    pub removed_paths: Vec<PagePath>,
    /// `observations` rows in a **different** project, deleted collaterally
    /// because their `session_id` is this session
    /// (`observations.session_id` is `ON DELETE CASCADE`, without regard to
    /// the observation's own `project_id`) — the same shape
    /// [`PurgeSummary::collateral_observations_deleted`] guards against, one
    /// level down at session granularity.
    pub collateral_observations_deleted: u64,
    /// `handoffs` rows in a different project whose `from_session_id` or
    /// `accepted_by_session` is set to `NULL` (not deleted — those columns
    /// are `ON DELETE SET NULL`) because they referenced this session.
    pub collateral_handoffs_denulled: u64,
    /// Whether the freed bytes were reclaimed (`VACUUM` ran). Always `false`
    /// for a [`PurgeMode::Preview`] run — nothing was deleted, so there is
    /// nothing to reclaim.
    pub compacted: bool,
}

/// Delete one session and everything addressable from it, within one scope.
///
/// # Scope containment
///
/// This is a destructive operation driven by a caller-supplied id, so the
/// scope is enforced structurally rather than trusted:
///
/// - the session must exist **and** belong to `(workspace_id, project_id)`;
///   a session id from another scope is [`StoreError::NotFound`] and nothing
///   is deleted;
/// - every statement is additionally filtered on `workspace_id` and
///   `project_id` wherever the table carries them, so even a mismatched id
///   cannot reach a row in another workspace or project;
/// - derived pages are deleted by **id**, from a set collected and
///   scope-checked first — never by path alone. Two projects may hold the
///   same `sessions/<uuid>.md` path, and hand-written versions can share the
///   path with the session's own; only the recorded summary and versions
///   whose frontmatter `session_id` names this session are collected.
///
/// # Ordering
///
/// `auto_improve_runs.session_id`, `handoffs.from_session_id`,
/// `handoffs.accepted_by_session` and `pages.supersedes` are all
/// `ON DELETE SET NULL`. Cutting the session first nulls the pointers needed
/// to find what it produced, so every target is collected before anything is
/// deleted.
///
/// # What is deliberately *not* deleted
///
/// Handoffs this session **accepted** but did not author. Their summary text
/// belongs to the authoring session; accepting one does not transfer
/// ownership, and removing it would destroy another session's record. Those
/// rows keep their content and lose only the `accepted_by_session` pointer,
/// via the existing `ON DELETE SET NULL`.
///
/// `mode = `[`PurgeMode::Preview`] runs every count above — including the two
/// collateral ones — and returns without ever issuing a `DELETE`, the
/// tombstone insert, or the audit row: the transaction so far has only ever
/// read, so rolling it back is free. The counts are read the same way the
/// confirmed call itself decides what to delete — not a separately
/// maintained estimate — but they are a snapshot, not a promise: a write
/// between the preview and a later `--confirm` can change them.
pub fn purge_session(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    session_id: SessionId,
    author_id: Option<ai_memory_core::UserId>,
    compaction: Compaction,
    mode: PurgeMode,
) -> StoreResult<PurgeSessionSummary> {
    purge_session_with_owner(
        conn,
        workspace_id,
        project_id,
        session_id,
        author_id,
        compaction,
        mode,
        None,
    )
}

// Ownership is checked inside the deletion transaction, including previews.
#[allow(clippy::too_many_arguments)]
pub(crate) fn purge_session_with_owner(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    session_id: SessionId,
    author_id: Option<ai_memory_core::UserId>,
    compaction: Compaction,
    mode: PurgeMode,
    owner: Option<&ai_memory_core::IdentityKey>,
) -> StoreResult<PurgeSessionSummary> {
    let wid = workspace_id.as_bytes();
    let pid = project_id.as_bytes();
    let sid = session_id.as_bytes();
    let tx = conn.transaction()?;

    // The session must live in this scope. A mismatch is NotFound, not a
    // silent no-op: the caller asked to delete something and must learn that
    // it did not happen.
    let in_scope: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sessions \
         WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3",
        rusqlite::params![&sid[..], &wid[..], &pid[..]],
        |row| row.get(0),
    )?;
    if in_scope == 0 {
        return Err(StoreError::NotFound(format!(
            "session {session_id} not found in this workspace/project"
        )));
    }

    if let Some(owner) = owner {
        let user = author_id.ok_or(StoreError::Forbidden("operator required"))?;
        let authz = crate::project_authz::resolve_project_authz_strict(
            &tx,
            workspace_id,
            project_id,
            &crate::ProjectPrincipal::user(user),
            true,
        )?;
        crate::authorize_project(&authz, crate::ProjectAccess::Write)
            .map_err(|_| StoreError::Forbidden("project write access required"))?;
        let owned: bool = tx.query_row(
            "SELECT actor_user = ?4 FROM sessions WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3",
            rusqlite::params![&sid[..], &wid[..], &pid[..], owner.storage_key()],
            |row| Ok(row.get::<_, Option<bool>>(0)?.unwrap_or(false)),
        )?;
        if !owned {
            return Err(StoreError::NotFound("session not found".into()));
        }
    }

    // ---- collect, before anything is cut ----

    // The recorded summary, plus every version at the session's page path
    // whose frontmatter names this session — the key each session-page
    // writer stamps, and the one OKF derives `sources` from. Manual edits at
    // that path, before, after or between summaries, carry no such key.
    let page_ids: Vec<Vec<u8>> = {
        let mut stmt = tx.prepare(
            "SELECT id FROM pages \
              WHERE workspace_id = ?2 AND project_id = ?3 \
                AND (id = (SELECT summary_page_id FROM sessions WHERE id = ?1) \
                     OR (path = ?4 AND json_extract(frontmatter_json, '$.session_id') = ?5))",
        )?;
        stmt.query_map(
            rusqlite::params![
                &sid[..],
                &wid[..],
                &pid[..],
                format!("sessions/{session_id}.md"),
                session_id.to_string()
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let removed_paths: Vec<PagePath> = if page_ids.is_empty() {
        Vec::new()
    } else {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT path FROM pages \
              WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3",
        )?;
        let mut paths = Vec::new();
        for id in &page_ids {
            let found: Option<String> = stmt
                .query_row(rusqlite::params![&id[..], &wid[..], &pid[..]], |row| {
                    row.get(0)
                })
                .optional()?;
            if let Some(path) = found {
                let path = PagePath::new(path)?;
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
        paths
    };

    let run_ids: Vec<Vec<u8>> = {
        let mut stmt = tx.prepare(
            "SELECT id FROM auto_improve_runs \
              WHERE session_id = ?1 AND workspace_id = ?2 AND project_id = ?3",
        )?;
        stmt.query_map(rusqlite::params![&sid[..], &wid[..], &pid[..]], |row| {
            row.get::<_, Vec<u8>>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };

    // A later manual rewrite at this path is still the live wiki file, and
    // must survive. This used to be answered by re-querying `is_latest`
    // AFTER the `DELETE FROM pages` loop below had already run — which only
    // works when a `DELETE` actually happens. Restructured (not a behavior
    // fix: the two computations agree on every existing test) to answer the
    // identical question before anything is cut, by excluding this purge's
    // own `page_ids` from the live rows found at each path instead of
    // re-checking `is_latest` post-delete. That lets a [`PurgeMode::Preview`]
    // run predict the same set a [`PurgeMode::Commit`] run would actually
    // remove, without ever issuing a `DELETE` to find out.
    let removed_paths = {
        let mut stmt = tx.prepare(
            "SELECT id FROM pages \
              WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND is_latest = 1",
        )?;
        let mut paths_to_remove = Vec::new();
        for path in removed_paths {
            let live_ids: Vec<Vec<u8>> = stmt
                .query_map(
                    rusqlite::params![&wid[..], &pid[..], path.as_str()],
                    |row| row.get::<_, Vec<u8>>(0),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let has_live_page = live_ids.iter().any(|id| !page_ids.contains(id));
            if !has_live_page {
                paths_to_remove.push(path);
            }
        }
        paths_to_remove
    };

    // Collateral damage in OTHER projects, the same shape [`purge_project`]
    // guards against, one level down at session granularity:
    // `observations.session_id` is `ON DELETE CASCADE` (V01) with no regard
    // for the observation's own `project_id`, so an observation stamped into
    // a sibling project by this session is deleted right along with it.
    let collateral_observations_deleted: u64 = tx.query_row(
        "SELECT COUNT(*) FROM observations WHERE session_id = ?1 AND project_id != ?2",
        rusqlite::params![&sid[..], &pid[..]],
        |row| row.get(0),
    )?;
    // `handoffs.from_session_id` / `accepted_by_session` are `ON DELETE SET
    // NULL` (V02): a handoff living in another project — authored by this
    // session, or accepted by it — is not deleted, but loses the link back
    // to it.
    let collateral_handoffs_denulled: u64 = tx.query_row(
        "SELECT COUNT(*) FROM handoffs \
         WHERE project_id != ?1 AND (from_session_id = ?2 OR accepted_by_session = ?2)",
        rusqlite::params![&pid[..], &sid[..]],
        |row| row.get(0),
    )?;

    if owner.is_some() && (collateral_observations_deleted > 0 || collateral_handoffs_denulled > 0)
    {
        return Err(StoreError::InvalidState(
            "session spans projects; an administrator must purge it".into(),
        ));
    }

    if mode == PurgeMode::Preview {
        // Same counts a confirmed purge would produce, read the same way it
        // decides what to delete — via `SELECT`, never a `DELETE` rolled
        // back. Nothing was written, so rolling back here is free.
        let observations_deleted: u64 = tx.query_row(
            "SELECT COUNT(*) FROM observations \
              WHERE session_id = ?1 AND workspace_id = ?2 AND project_id = ?3",
            rusqlite::params![&sid[..], &wid[..], &pid[..]],
            |row| row.get(0),
        )?;
        // Authored only. See the note above about accepted handoffs.
        let handoffs_deleted: u64 = tx.query_row(
            "SELECT COUNT(*) FROM handoffs \
              WHERE from_session_id = ?1 AND workspace_id = ?2 AND project_id = ?3",
            rusqlite::params![&sid[..], &wid[..], &pid[..]],
            |row| row.get(0),
        )?;
        tx.rollback()?;
        return Ok(PurgeSessionSummary {
            observations_deleted,
            handoffs_deleted,
            pages_deleted: page_ids.len() as u64,
            auto_improve_runs_deleted: run_ids.len() as u64,
            removed_paths,
            collateral_observations_deleted,
            collateral_handoffs_denulled,
            compacted: false,
        });
    }

    // ---- delete, innermost first ----

    for run in &run_ids {
        tx.execute(
            "DELETE FROM auto_improve_rejections \
              WHERE source_run_id = ?1 AND workspace_id = ?2 AND project_id = ?3",
            rusqlite::params![&run[..], &wid[..], &pid[..]],
        )?;
    }
    let auto_improve_runs_deleted = tx.execute(
        "DELETE FROM auto_improve_runs \
          WHERE session_id = ?1 AND workspace_id = ?2 AND project_id = ?3",
        rusqlite::params![&sid[..], &wid[..], &pid[..]],
    )? as u64;

    // Authored only. See the note above about accepted handoffs.
    let handoffs_deleted = tx.execute(
        "DELETE FROM handoffs \
          WHERE from_session_id = ?1 AND workspace_id = ?2 AND project_id = ?3",
        rusqlite::params![&sid[..], &wid[..], &pid[..]],
    )? as u64;

    // Pages by id, scoped. Cascades `page_embeddings` and fires `pages_fts_ad`.
    let mut pages_deleted = 0u64;
    for id in &page_ids {
        pages_deleted += tx.execute(
            "DELETE FROM pages WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3",
            rusqlite::params![&id[..], &wid[..], &pid[..]],
        )? as u64;
    }
    // Deleted explicitly rather than left to the cascade so the row count is
    // known and can be reported. Measured: this does *not* change what the
    // FTS index retains — with an external-content table the cascade already
    // makes the text unsearchable, and the tokens stay in the FTS5 segments
    // either way until a `rebuild`. See the scope note on this function.
    let observations_deleted = tx.execute(
        "DELETE FROM observations \
          WHERE session_id = ?1 AND workspace_id = ?2 AND project_id = ?3",
        rusqlite::params![&sid[..], &wid[..], &pid[..]],
    )? as u64;

    // Profile evidence harvested from this session's prompts. A candidate
    // keeps the user's own sentence (`statement`, `quote`), so one left behind
    // would let a later convergence write that sentence into a profile page.
    // Not scoped to this project: the harvest files a candidate under the
    // project of the prompt it came from, and a prompt this session recorded
    // in another project is deleted with it by the `observations` cascade
    // (`collateral_observations_deleted`). A session id names one session, so
    // `session:<id>` matches only this session's evidence.
    tx.execute(
        "DELETE FROM profile_candidates WHERE source_kind = 'prompt' AND source_ref = ?1",
        rusqlite::params![format!("session:{session_id}")],
    )?;

    // Query-signal associations (#1941) this session wrote last carry its
    // query text. The row goes with the session, even when earlier sessions
    // also confirmed it: the text is the user's, and the boost is a
    // convenience that the next confirming session rebuilds. Not scoped to
    // this project: a row is filed under the QUERIED project, so a session
    // that searched a sibling scope left its text there. No index covers
    // `last_session`; this rare path scans the opt-in table rather than make
    // every signal upsert maintain one.
    tx.execute(
        "DELETE FROM query_page_signals WHERE last_session = ?1",
        rusqlite::params![session_id.to_string()],
    )?;

    // Opt-in retrieval history (#2038) this session recorded. Not scoped to
    // this project, for the reason the query signals above are not: a record
    // is filed under the project the session QUERIED, so a session that
    // searched a sibling scope left its query text there. A session id names
    // one session, so the delete reaches only this session's rows; the per-hit
    // rows cascade from it.
    tx.execute(
        "DELETE FROM retrieval_history WHERE session_id = ?1",
        rusqlite::params![&sid[..]],
    )?;

    // Map-reduce consolidation checkpoints for this session. FK cascade covers
    // this when foreign_keys = ON; the explicit delete guarantees cleanup even
    // on connections that did not enable foreign keys.
    tx.execute(
        "DELETE FROM consolidation_chunk_progress \
          WHERE workspace_id = ?1 AND project_id = ?2 AND session_id = ?3",
        rusqlite::params![&wid[..], &pid[..], &sid[..]],
    )?;

    // Tombstone before the row goes, in the same transaction: a purge that
    // committed the deletion but not the tombstone would be undone by the
    // next spool drain (#387).
    tx.execute(
        "INSERT INTO purged_sessions (session_id, workspace_id, project_id, purged_at) \
         VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT(session_id) DO UPDATE SET purged_at = excluded.purged_at",
        rusqlite::params![
            &sid[..],
            &wid[..],
            &pid[..],
            Timestamp::now().as_microsecond()
        ],
    )?;

    // Finally the session itself; cascades scheduler claims and
    // consolidation jobs, which hold no content of their own.
    tx.execute(
        "DELETE FROM sessions WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3",
        rusqlite::params![&sid[..], &wid[..], &pid[..]],
    )?;

    audit(
        &tx,
        "purge_session",
        Some(wid),
        Some(pid),
        None,
        author_id.as_ref().map(ai_memory_core::UserId::as_bytes),
        Timestamp::now().as_microsecond(),
    )?;

    tx.commit()?;

    if compaction == Compaction::Reclaim {
        reclaim_freed_pages(conn)?;
    }

    Ok(PurgeSessionSummary {
        observations_deleted,
        handoffs_deleted,
        pages_deleted,
        auto_improve_runs_deleted,
        removed_paths,
        collateral_observations_deleted,
        collateral_handoffs_denulled,
        compacted: compaction == Compaction::Reclaim,
    })
}

/// Whether `(workspace_id, project_id)` — or the whole workspace — was purged
/// and tombstoned by [`purge_project`] / [`delete_workspace`] (#607).
///
/// Returns true when either an exact project tombstone exists or a
/// whole-workspace tombstone (the `zeroblob(16)` sentinel project id) covers
/// the workspace. `reindex` calls this before recreating a scope from on-disk
/// `_meta.md`, so a purge whose file removal crashed cannot be resurrected.
pub fn scope_is_purged(
    conn: &Connection,
    workspace_id: &WorkspaceId,
    project_id: &ProjectId,
) -> StoreResult<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM purged_scopes \
             WHERE workspace_id = ?1 AND (project_id = ?2 OR project_id = zeroblob(16)) \
             LIMIT 1",
            rusqlite::params![workspace_id.as_bytes(), project_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Session ids tombstoned by `purge_session` in one scope.
///
/// The scope-level twin of [`scope_is_purged`], read the same way and for the
/// same reason: a purge whose page-file removal did not complete leaves the
/// markdown on disk, and the wiki reindex must not put it back (#701). Loaded
/// once per directory per reindex pass rather than once per page — a purged
/// scope is one row, but a project accumulates one purged session per purge.
///
/// # Errors
/// Propagates SQL errors.
pub fn purged_session_ids(
    conn: &Connection,
    workspace_id: &WorkspaceId,
    project_id: &ProjectId,
) -> StoreResult<Vec<SessionId>> {
    let mut stmt = conn.prepare(
        "SELECT session_id FROM purged_sessions \
         WHERE workspace_id = ?1 AND project_id = ?2",
    )?;
    let rows = stmt.query_map(
        rusqlite::params![workspace_id.as_bytes(), project_id.as_bytes()],
        |row| row.get::<_, Vec<u8>>(0),
    )?;
    let mut out = Vec::new();
    for row in rows {
        out.push(SessionId::from_slice(&row?)?);
    }
    Ok(out)
}

/// One recorded bootstrap chunk, as loaded by [`load_bootstrap_progress`].
#[derive(Debug, Clone)]
pub struct BootstrapChunkRecord {
    /// Position of this chunk in the run's chunk plan (0-based).
    pub chunk_index: u32,
    /// The chunk's `BootstrapPage` batch, serialized as JSON.
    pub pages_json: String,
    /// The chunk's LLM-authored rationale.
    pub rationale: String,
}

/// Durably record one completed bootstrap chunk's output (#621).
///
/// `INSERT OR REPLACE` makes this idempotent: a non-resume run still records
/// every chunk (so a later `--resume` has something to reuse), and re-running
/// the same chunk index just overwrites its row.
///
/// # Errors
/// Returns [`StoreError`] if the SQL statement fails.
pub fn record_bootstrap_chunk(
    conn: &Connection,
    fingerprint: &str,
    chunk_index: u32,
    pages_json: &str,
    rationale: &str,
) -> StoreResult<()> {
    conn.execute(
        "INSERT OR REPLACE INTO bootstrap_chunk_progress \
         (fingerprint, chunk_index, pages_json, rationale, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            fingerprint,
            chunk_index,
            pages_json,
            rationale,
            Timestamp::now().as_microsecond(),
        ],
    )?;
    Ok(())
}

/// Load every recorded chunk for `fingerprint`, ordered by `chunk_index` — the
/// order `bootstrap --resume` needs to seed its `pages_by_path` accumulator.
///
/// # Errors
/// Returns [`StoreError`] if the SQL statement fails.
pub fn load_bootstrap_progress(
    conn: &Connection,
    fingerprint: &str,
) -> StoreResult<Vec<BootstrapChunkRecord>> {
    let mut stmt = conn.prepare(
        "SELECT chunk_index, pages_json, rationale FROM bootstrap_chunk_progress \
         WHERE fingerprint = ?1 ORDER BY chunk_index",
    )?;
    let rows = stmt
        .query_map(params![fingerprint], |row| {
            Ok(BootstrapChunkRecord {
                chunk_index: row.get(0)?,
                pages_json: row.get(1)?,
                rationale: row.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Delete every recorded chunk for `fingerprint`. Called once a bootstrap run
/// completes successfully — a fresh run has nothing left to resume.
///
/// # Errors
/// Returns [`StoreError`] if the SQL statement fails.
pub fn clear_bootstrap_progress(conn: &Connection, fingerprint: &str) -> StoreResult<()> {
    conn.execute(
        "DELETE FROM bootstrap_chunk_progress WHERE fingerprint = ?1",
        params![fingerprint],
    )?;
    Ok(())
}

/// One recorded map-reduce consolidation stage, loaded for resume.
/// Reuse decisions compare the content fingerprint, so the table's
/// `created_at` bookkeeping column cannot change which stages resume.
#[derive(Debug, Clone)]
pub struct ConsolidationChunkRecord {
    /// Content-derived fingerprint of the stage.
    pub chunk_fingerprint: String,
    /// The stage's validated output, serialized as JSON.
    pub extraction_json: String,
}

/// Durably record one validated map-reduce stage. The scope triple is part
/// of the primary key, so a foreign scope can neither read nor clobber it.
///
/// # Errors
/// Returns [`StoreError`] if the SQL statement fails.
pub fn record_consolidation_chunk(
    conn: &Connection,
    workspace_id: &WorkspaceId,
    project_id: &ProjectId,
    session_id: &SessionId,
    chunk_fingerprint: &str,
    extraction_json: &str,
) -> StoreResult<()> {
    conn.execute(
        "INSERT OR REPLACE INTO consolidation_chunk_progress \
         (workspace_id, project_id, session_id, chunk_fingerprint, extraction_json, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            session_id.as_bytes(),
            chunk_fingerprint,
            extraction_json,
            Timestamp::now().as_microsecond(),
        ],
    )?;
    Ok(())
}

/// Load every recorded stage for one session's scope, ordered by
/// fingerprint — deterministic and independent of the wall clock.
///
/// # Errors
/// Returns [`StoreError`] if the SQL statement fails.
pub fn load_consolidation_chunks(
    conn: &Connection,
    workspace_id: &WorkspaceId,
    project_id: &ProjectId,
    session_id: &SessionId,
) -> StoreResult<Vec<ConsolidationChunkRecord>> {
    let mut stmt = conn.prepare(
        "SELECT chunk_fingerprint, extraction_json \
         FROM consolidation_chunk_progress \
         WHERE workspace_id = ?1 AND project_id = ?2 AND session_id = ?3 \
         ORDER BY chunk_fingerprint",
    )?;
    let rows = stmt
        .query_map(
            params![
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                session_id.as_bytes(),
            ],
            |row| {
                Ok(ConsolidationChunkRecord {
                    chunk_fingerprint: row.get(0)?,
                    extraction_json: row.get(1)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Delete every recorded stage for one session's scope. Called after a
/// successful publication; a crash before this delete is reconciled by the
/// anchor page's marker.
///
/// # Errors
/// Returns [`StoreError`] if the SQL statement fails.
pub fn clear_consolidation_chunks(
    conn: &Connection,
    workspace_id: &WorkspaceId,
    project_id: &ProjectId,
    session_id: &SessionId,
) -> StoreResult<()> {
    conn.execute(
        "DELETE FROM consolidation_chunk_progress \
         WHERE workspace_id = ?1 AND project_id = ?2 AND session_id = ?3",
        params![
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            session_id.as_bytes(),
        ],
    )?;
    Ok(())
}

/// Delete a project's rows inside one transaction.
///
/// This is a *logical* delete unless `compaction` is [`Compaction::Reclaim`].
/// The rows are gone and nothing reaches them through the API or search, but
/// their bytes remain in free pages of the database file until it is
/// rewritten — as with any SQLite delete. Neither mode is forensic erasure:
/// the wiki git history and any earlier backup still hold the content.
///
/// Execution order:
/// 1. Count rows in each dependent table (pages/all versions, sessions,
///    observations, handoffs, embeddings) before the delete so we can
///    report how many rows were removed.
/// 2. Collect all distinct page paths stored under the project — these are
///    the on-disk files the caller must clean up after this function returns.
/// 3. DELETE FROM projects WHERE id = ? — the ON DELETE CASCADE clauses in
///    V01 + V02 propagate the delete to pages, sessions, observations,
///    handoffs, and page_embeddings automatically.
/// 4. Commit and return the [`PurgeSummary`].
///
/// The `workspace_project_label` string is passed in by the caller (the
/// admin handler has the human-readable names; the writer only has IDs) and
/// forwarded verbatim into [`PurgeSummary::label`] for logging.
///
/// `force` overrides the live-managed-run guard (step 0): `workstreams`
/// cascades out of `projects`, so purging a scope whose lease is still live
/// would delete the lease row out from under a running agent.
///
/// `mode = `[`PurgeMode::Preview`] runs every count above — including the two
/// collateral ones — and then returns without ever issuing the `DELETE`, the
/// tombstone insert, or the audit row: the transaction so far has only ever
/// read, so rolling it back is free. This intentionally does *not* run the
/// delete and roll it back (as [`move_session`]'s dry run does): on a large
/// project that would hold the single writer actor (invariant #2) for as
/// long as a real purge takes, and every hook capture queued behind it pays
/// for that. The counts are what the confirmed call *would* delete, read the
/// same way the confirmed call itself decides what to delete — not a
/// separately-maintained estimate — but they are a snapshot, not a promise:
/// a write between the preview and a later `--confirm` can change them.
///
/// # Errors
/// Returns [`StoreError::ManagedRunActive`] when a managed run's lease is
/// still live and `force` is false, or [`StoreError`] if any SQL statement
/// fails. The transaction is rolled back automatically on error.
#[allow(clippy::too_many_arguments)]
pub fn purge_project(
    conn: &mut Connection,
    workspace_id: &WorkspaceId,
    project_id: &ProjectId,
    workspace_project_label: &str,
    author_id: Option<ai_memory_core::UserId>,
    force: bool,
    compaction: Compaction,
    mode: PurgeMode,
) -> StoreResult<PurgeSummary> {
    let tx = conn.transaction()?;

    let count = |sql: &str, id: &[u8]| -> StoreResult<u64> {
        let n: Option<i64> = tx
            .query_row(sql, rusqlite::params![id], |row| row.get(0))
            .optional()?;
        Ok(u64::try_from(n.unwrap_or(0)).unwrap_or(0))
    };

    let pid = project_id.as_bytes();

    // Managed workstreams cascade out of `projects`, and `managed_runs`
    // cascades out of them. A live run's lease row would go with them, which
    // leaves the running agent heartbeating a run id that no longer exists —
    // `409 managed run lease is not active`, every 30s, with its transcript
    // unable to reach any ledger. Refuse unless the operator insists.
    //
    // `state = 'active'` alone is NOT liveness: a crashed wrapper leaves that
    // row untouched, and the only sweep that flips it to `'expired'` runs
    // inside `workstream::prepare_run`. Without the lease-expiry predicate a
    // single crashed agent would block every future purge of the project
    // until someone launched another managed run. The lease is short (90s,
    // extended by heartbeat), so `lease_expires_at > now` is the real signal.
    let now = Timestamp::now().as_microsecond();
    let active_runs: Vec<(String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT w.name, mr.agent_kind FROM managed_runs mr \
             JOIN workstreams w ON w.id = mr.workstream_id \
             WHERE w.project_id = ?1 AND mr.state = 'active' \
               AND mr.lease_expires_at > ?2",
        )?;
        stmt.query_map(rusqlite::params![&pid[..], now], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !active_runs.is_empty() && !force {
        let mut names: Vec<String> = active_runs
            .iter()
            .map(|(workstream, agent)| format!("'{workstream}' ({agent})"))
            .collect();
        names.sort();
        names.dedup();
        return Err(StoreError::ManagedRunActive {
            count: active_runs.len() as u64,
            workstreams: names.join(", "),
        });
    }
    let pages_deleted = count("SELECT COUNT(*) FROM pages WHERE project_id = ?1", &pid[..])?;
    let sessions_deleted = count(
        "SELECT COUNT(*) FROM sessions WHERE project_id = ?1",
        &pid[..],
    )?;
    let observations_deleted = count(
        "SELECT COUNT(*) FROM observations WHERE project_id = ?1",
        &pid[..],
    )?;
    let handoffs_deleted = count(
        "SELECT COUNT(*) FROM handoffs WHERE project_id = ?1",
        &pid[..],
    )?;
    // page_embeddings cascade through pages; count pages that have them.
    let embeddings_deleted = count(
        "SELECT COUNT(*) FROM page_embeddings \
         WHERE page_id IN (SELECT id FROM pages WHERE project_id = ?1)",
        &pid[..],
    )?;

    let workstreams_deleted = count(
        "SELECT COUNT(*) FROM workstreams WHERE project_id = ?1",
        &pid[..],
    )?;
    let managed_runs_deleted = count(
        "SELECT COUNT(*) FROM managed_runs WHERE workstream_id IN \
         (SELECT id FROM workstreams WHERE project_id = ?1)",
        &pid[..],
    )?;

    // Collateral damage in OTHER projects, via `sessions` cascading out of
    // this one. `observations.session_id` is `ON DELETE CASCADE` (V01) with
    // no regard for the observation's own `project_id`, so an observation
    // stamped into a sibling project — the same split the incident this
    // preview guards against turns on — is deleted right along with the
    // session that wrote it, even though nothing in that sibling project's
    // own row count says so.
    let collateral_observations_deleted = count(
        "SELECT COUNT(*) FROM observations \
         WHERE project_id != ?1 \
           AND session_id IN (SELECT id FROM sessions WHERE project_id = ?1)",
        &pid[..],
    )?;
    // `handoffs.from_session_id` / `accepted_by_session` are `ON DELETE SET
    // NULL` (V02): a handoff living in another project is not deleted, but
    // loses the link back to whichever of this project's sessions authored
    // or accepted it.
    let collateral_handoffs_denulled = count(
        "SELECT COUNT(*) FROM handoffs \
         WHERE project_id != ?1 \
           AND ( \
             from_session_id IN (SELECT id FROM sessions WHERE project_id = ?1) \
             OR accepted_by_session IN (SELECT id FROM sessions WHERE project_id = ?1) \
           )",
        &pid[..],
    )?;

    // Collect all distinct on-disk paths for the caller to clean up.
    // We use DISTINCT because multiple versions of the same logical page
    // share a path; the file only exists once. The statement must be
    // dropped before we call tx.commit() to release the borrow on `tx`.
    let page_paths: Vec<String> = {
        let mut path_stmt = tx.prepare("SELECT DISTINCT path FROM pages WHERE project_id = ?1")?;
        path_stmt
            .query_map(rusqlite::params![&pid[..]], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?
    };

    // Same idea for the workstream segment directories: the rows go with the
    // cascade but `raw/workstreams/<id>/` needs post-commit filesystem
    // cleanup. Decode through the typed id so the reported string matches the
    // directory name `write_segment` builds from `WorkstreamId::to_string`; a
    // malformed blob is a corrupt row, so surface it rather than silently
    // shortening the cleanup list.
    let workstream_ids: Vec<String> = {
        let mut stmt = tx.prepare("SELECT id FROM workstreams WHERE project_id = ?1")?;
        let rows = stmt
            .query_map(rusqlite::params![&pid[..]], |row| row.get::<_, Vec<u8>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|raw| ai_memory_core::WorkstreamId::from_slice(&raw).map(|id| id.to_string()))
            .collect::<Result<Vec<_>, _>>()?
    };

    if mode == PurgeMode::Preview {
        // Nothing was written — every statement above was a `SELECT` — so
        // rolling back here is immediate; it never had to pay for the
        // `DELETE FROM projects` cascade this function's `Commit` mode runs
        // below, which is the whole point (see `PurgeMode::Preview`'s doc).
        tx.rollback()?;
        return Ok(PurgeSummary {
            label: workspace_project_label.to_string(),
            page_paths,
            pages_deleted,
            sessions_deleted,
            observations_deleted,
            handoffs_deleted,
            embeddings_deleted,
            collateral_observations_deleted,
            collateral_handoffs_denulled,
            workstreams_deleted,
            managed_runs_deleted,
            workstream_ids,
            compacted: false,
        });
    }

    // Query signals and retrieval history this project's sessions filed under
    // OTHER projects carry their query text; the cascade below only reaches
    // this project's rows.
    // Must run before the cascade removes the sessions it matches against.
    // A project id paired with another workspace deletes no project, so it
    // must not take that live project's signals or history either.
    let owned: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1 AND workspace_id = ?2)",
        rusqlite::params![&pid[..], workspace_id.as_bytes()],
        |row| row.get(0),
    )?;
    if owned {
        delete_query_signals_of_sessions(&tx, "project_id = ?1", &pid[..])?;
        delete_retrieval_history_of_sessions(&tx, "project_id = ?1", &pid[..])?;
    }

    // Explicit cleanup for map-reduce checkpoints alongside the FK cascade.
    tx.execute(
        "DELETE FROM consolidation_chunk_progress \
          WHERE workspace_id = ?1 AND project_id = ?2",
        rusqlite::params![workspace_id.as_bytes(), &pid[..]],
    )?;

    // Cascade handles pages / sessions / observations / handoffs /
    // page_embeddings. The workspace row is intentionally left intact —
    // other projects may still live there.
    tx.execute(
        "DELETE FROM projects WHERE id = ?1 AND workspace_id = ?2",
        rusqlite::params![&pid[..], workspace_id.as_bytes()],
    )?;

    // Tombstone the scope so a `reindex` cannot resurrect it from an on-disk
    // directory the post-commit file removal failed to (or crashed before)
    // deleting. Written in the same transaction as the DELETE so the deletion
    // and its terminality commit atomically (#607). `INSERT OR REPLACE` keeps
    // a repeated purge idempotent and refreshes `purged_at`.
    tx.execute(
        "INSERT OR REPLACE INTO purged_scopes (workspace_id, project_id, purged_at) \
         VALUES (?1, ?2, ?3)",
        rusqlite::params![workspace_id.as_bytes(), &pid[..], now],
    )?;

    // Attributed audit trail for the destructive purge. `page_id` is None
    // (the whole project is gone); the operator identity comes from the
    // authenticated request (NULL when single-user / unauthenticated).
    audit(
        &tx,
        "purge_project",
        Some(workspace_id.as_bytes()),
        Some(project_id.as_bytes()),
        None,
        author_id.as_ref().map(ai_memory_core::UserId::as_bytes),
        Timestamp::now().as_microsecond(),
    )?;

    tx.commit()?;

    let compacted = compaction == Compaction::Reclaim;
    if compacted {
        reclaim_freed_pages(conn)?;
    }

    Ok(PurgeSummary {
        label: workspace_project_label.to_string(),
        page_paths,
        pages_deleted,
        sessions_deleted,
        observations_deleted,
        handoffs_deleted,
        embeddings_deleted,
        collateral_observations_deleted,
        collateral_handoffs_denulled,
        workstreams_deleted,
        managed_runs_deleted,
        workstream_ids,
        compacted,
    })
}

/// Delete the query-signal rows (#1941) whose `last_session` is one of the
/// sessions `sessions_where` selects, in any project.
///
/// A signal row is filed under the project that was queried, not the one the
/// session belongs to, so a purge's own cascade misses the rows its sessions
/// left in sibling scopes — and each still holds the session's query text.
/// `last_session` is the session id's hyphenated text form (see
/// [`record_query_page_signal`]), rebuilt here from the blob key so the delete
/// is one statement rather than a per-session loop.
fn delete_query_signals_of_sessions(
    tx: &rusqlite::Transaction<'_>,
    sessions_where: &str,
    id: &[u8],
) -> StoreResult<u64> {
    let sql = format!(
        "DELETE FROM query_page_signals WHERE last_session IN ( \
           SELECT lower(substr(hex(id), 1, 8) || '-' || substr(hex(id), 9, 4) || '-' \
                     || substr(hex(id), 13, 4) || '-' || substr(hex(id), 17, 4) || '-' \
                     || substr(hex(id), 21, 12)) \
             FROM sessions WHERE {sessions_where})"
    );
    Ok(tx.execute(&sql, rusqlite::params![id])? as u64)
}

/// Delete the retrieval-history records (#2038) of the sessions
/// `sessions_where` selects, in any project.
///
/// Like a query signal, a record is filed under the project that was queried,
/// so a purge's own cascade misses the records its sessions left in sibling
/// scopes, and each still holds the session's query text. The per-hit rows
/// cascade from the delete. No index leads with `session_id`; this rare path
/// scans the opt-in table rather than make every record maintain one.
fn delete_retrieval_history_of_sessions(
    tx: &rusqlite::Transaction<'_>,
    sessions_where: &str,
    id: &[u8],
) -> StoreResult<u64> {
    let sql = format!(
        "DELETE FROM retrieval_history WHERE session_id IN ( \
           SELECT id FROM sessions WHERE {sessions_where})"
    );
    Ok(tx.execute(&sql, rusqlite::params![id])? as u64)
}

/// Summary returned by [`delete_workspace`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DeleteWorkspaceSummary {
    /// Projects removed (0 when the workspace was already empty).
    pub projects_deleted: u64,
    /// `pages` rows removed via cascade (all versions).
    pub pages_deleted: u64,
    /// `sessions` rows removed via cascade.
    pub sessions_deleted: u64,
    /// `observations` rows removed via cascade.
    pub observations_deleted: u64,
    /// `handoffs` rows removed via cascade (every handoff whose own
    /// `workspace_id` is this workspace, not just the ones this workspace's
    /// sessions authored or accepted).
    pub handoffs_deleted: u64,
    /// `page_embeddings` rows removed via cascade (cascades through pages).
    pub embeddings_deleted: u64,
    /// `observations` rows belonging to a **different** workspace, deleted
    /// collaterally because `observations.session_id` is `ON DELETE CASCADE`
    /// to `sessions` without regard to the observation's own `workspace_id`
    /// — the same shape [`PurgeSummary::collateral_observations_deleted`] and
    /// [`PurgeSessionSummary::collateral_observations_deleted`] guard
    /// against, one level up at workspace granularity.
    pub collateral_observations_deleted: u64,
    /// `handoffs` rows belonging to a different workspace whose
    /// `from_session_id` or `accepted_by_session` is about to be set to
    /// `NULL` (not deleted — those columns are `ON DELETE SET NULL`) because
    /// they referenced a session that lived in this workspace.
    pub collateral_handoffs_denulled: u64,
    /// Managed `workstreams` rows removed via cascade.
    pub workstreams_deleted: u64,
    /// `managed_runs` rows removed via cascade.
    pub managed_runs_deleted: u64,
    /// Pre-delete identifiers for post-commit raw-segment cleanup.
    pub workstream_ids: Vec<String>,
    /// Whether the freed bytes were reclaimed (`VACUUM` ran). False for a
    /// plain logical delete.
    pub compacted: bool,
}

/// Delete a workspace row. Refuses a workspace that still holds projects
/// unless `force` is set (the guard exists so a stray typo can't wipe a live
/// workspace). The `workspace_id` FKs are `ON DELETE CASCADE`, so a single
/// `DELETE FROM workspaces` also removes its projects / pages / sessions /
/// observations / handoffs / managed workstreams. The caller removes the
/// on-disk workspace and raw workstream directories afterwards.
///
/// `mode = `[`PurgeMode::Preview`] runs every count below — including the two
/// collateral ones — against the same rows in `projects`, `pages`, `sessions`,
/// `observations`, `handoffs`, `page_embeddings`, `workstreams` and
/// `managed_runs` the confirmed call would delete, then returns without ever
/// issuing the `DELETE`, the tombstone insert, or the reclaim: the
/// transaction so far has only ever read, so rolling it back is free (see
/// [`PurgeMode::Preview`]'s doc). The non-empty-workspace guard
/// runs identically under both modes, so a preview of a workspace that would
/// be refused reports the same [`StoreError::WorkspaceNotEmpty`] a confirmed
/// call would, rather than a set of counts that were never going to be
/// produced.
///
/// # Errors
/// [`StoreError::WorkspaceNotEmpty`] when it still holds projects and `force`
/// is false; [`StoreError::NotFound`] when the workspace does not exist.
pub fn delete_workspace(
    conn: &mut Connection,
    workspace_id: &WorkspaceId,
    force: bool,
    compaction: Compaction,
    mode: PurgeMode,
) -> StoreResult<DeleteWorkspaceSummary> {
    let tx = conn.transaction()?;
    let wid = workspace_id.as_bytes();

    // Checked up front, under both modes: a `Commit` run would otherwise only
    // discover a missing workspace via the `DELETE FROM workspaces` below
    // returning zero rows, and a `Preview` run issues no `DELETE` at all — so
    // without this, previewing a nonexistent workspace would silently return
    // every count as zero instead of `NotFound`, unlike every other lookup in
    // this codebase.
    let exists: i64 = tx.query_row(
        "SELECT COUNT(*) FROM workspaces WHERE id = ?1",
        rusqlite::params![&wid[..]],
        |row| row.get(0),
    )?;
    if exists == 0 {
        return Err(StoreError::NotFound("workspace".into()));
    }

    let count = |sql: &str| -> StoreResult<u64> {
        let n: Option<i64> = tx
            .query_row(sql, rusqlite::params![&wid[..]], |row| row.get(0))
            .optional()?;
        Ok(u64::try_from(n.unwrap_or(0)).unwrap_or(0))
    };

    let projects_deleted = count("SELECT COUNT(*) FROM projects WHERE workspace_id = ?1")?;
    if projects_deleted > 0 && !force {
        return Err(StoreError::WorkspaceNotEmpty(projects_deleted));
    }
    let pages_deleted = count("SELECT COUNT(*) FROM pages WHERE workspace_id = ?1")?;
    let sessions_deleted = count("SELECT COUNT(*) FROM sessions WHERE workspace_id = ?1")?;
    let observations_deleted = count("SELECT COUNT(*) FROM observations WHERE workspace_id = ?1")?;
    let handoffs_deleted = count("SELECT COUNT(*) FROM handoffs WHERE workspace_id = ?1")?;
    // page_embeddings cascade through pages; count pages that have them.
    let embeddings_deleted = count(
        "SELECT COUNT(*) FROM page_embeddings \
         WHERE page_id IN (SELECT id FROM pages WHERE workspace_id = ?1)",
    )?;
    let workstreams_deleted = count("SELECT COUNT(*) FROM workstreams WHERE workspace_id = ?1")?;
    let managed_runs_deleted = count(
        "SELECT COUNT(*) FROM managed_runs mr \
         JOIN workstreams w ON w.id = mr.workstream_id \
         WHERE w.workspace_id = ?1",
    )?;

    // Collateral damage in OTHER workspaces, via `sessions` cascading out of
    // this one. `observations.session_id` is `ON DELETE CASCADE` (V01) with
    // no regard for the observation's own `workspace_id`, so an observation
    // stamped into a different workspace's project — the same shape
    // `purge_project`'s preview guards against, one level up — is deleted
    // right along with the session that wrote it, even though nothing in
    // that other workspace's own row count says so.
    let collateral_observations_deleted = count(
        "SELECT COUNT(*) FROM observations \
         WHERE workspace_id != ?1 \
           AND session_id IN (SELECT id FROM sessions WHERE workspace_id = ?1)",
    )?;
    // `handoffs.from_session_id` / `accepted_by_session` are `ON DELETE SET
    // NULL` (V02): a handoff living in another workspace is not deleted, but
    // loses the link back to whichever of this workspace's sessions authored
    // or accepted it.
    let collateral_handoffs_denulled = count(
        "SELECT COUNT(*) FROM handoffs \
         WHERE workspace_id != ?1 \
           AND ( \
             from_session_id IN (SELECT id FROM sessions WHERE workspace_id = ?1) \
             OR accepted_by_session IN (SELECT id FROM sessions WHERE workspace_id = ?1) \
           )",
    )?;

    let workstream_ids: Vec<String> = {
        let mut stmt = tx.prepare("SELECT id FROM workstreams WHERE workspace_id = ?1")?;
        let rows = stmt
            .query_map(rusqlite::params![&wid[..]], |row| row.get::<_, Vec<u8>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|raw| ai_memory_core::WorkstreamId::from_slice(&raw).map(|id| id.to_string()))
            .collect::<Result<Vec<_>, _>>()?
    };

    if mode == PurgeMode::Preview {
        // Nothing was written — every statement above was a `SELECT` — so
        // rolling back here is immediate; it never had to pay for the
        // `DELETE FROM workspaces` cascade this function's `Commit` mode runs
        // below, which is the whole point (see `PurgeMode::Preview`'s doc).
        tx.rollback()?;
        return Ok(DeleteWorkspaceSummary {
            projects_deleted,
            pages_deleted,
            sessions_deleted,
            observations_deleted,
            handoffs_deleted,
            embeddings_deleted,
            collateral_observations_deleted,
            collateral_handoffs_denulled,
            workstreams_deleted,
            managed_runs_deleted,
            workstream_ids,
            compacted: false,
        });
    }

    // Same cross-scope query-signal and retrieval-history cleanup as
    // `purge_project`, before the cascade removes the sessions it matches
    // against.
    delete_query_signals_of_sessions(&tx, "workspace_id = ?1", &wid[..])?;
    delete_retrieval_history_of_sessions(&tx, "workspace_id = ?1", &wid[..])?;
    // Explicit cleanup for map-reduce checkpoints alongside the FK cascade.
    tx.execute(
        "DELETE FROM consolidation_chunk_progress WHERE workspace_id = ?1",
        rusqlite::params![&wid[..]],
    )?;
    let removed = tx.execute(
        "DELETE FROM workspaces WHERE id = ?1",
        rusqlite::params![&wid[..]],
    )?;
    if removed == 0 {
        return Err(StoreError::NotFound("workspace".into()));
    }

    // Whole-workspace tombstone (#607): a 16-byte all-zero project id marks the
    // entire workspace as purged so `reindex` cannot recreate it — or any of
    // its projects — from on-disk `_meta.md` that the post-commit directory
    // removal failed to delete. Same transaction as the DELETE for atomic
    // terminality.
    tx.execute(
        "INSERT OR REPLACE INTO purged_scopes (workspace_id, project_id, purged_at) \
         VALUES (?1, zeroblob(16), ?2)",
        rusqlite::params![&wid[..], Timestamp::now().as_microsecond()],
    )?;

    tx.commit()?;

    if compaction == Compaction::Reclaim {
        reclaim_freed_pages(conn)?;
    }

    Ok(DeleteWorkspaceSummary {
        projects_deleted,
        pages_deleted,
        sessions_deleted,
        observations_deleted,
        handoffs_deleted,
        embeddings_deleted,
        collateral_observations_deleted,
        collateral_handoffs_denulled,
        workstreams_deleted,
        managed_runs_deleted,
        workstream_ids,
        compacted: compaction == Compaction::Reclaim,
    })
}

/// Re-resolve every link whose literal target names a renamed workspace, under
/// either its old or its new name (#2731).
///
/// A rename keeps every `PageId`, so a `[[<old-name>/<project>:path]]` edge
/// keeps pointing at its page although no workspace carries that name any
/// more, and a `[[<new-name>/<project>:path]]` edge written before the rename
/// stays unresolved. A clean reindex resolves by literal coordinates, so do the
/// same here. A project-only `[[_global:path]]` edge names the default
/// workspace, including a legacy row that stores no workspace (#1042). Bare and
/// other project-only edges resolve through the source page's `workspace_id`,
/// which the rename leaves alone.
fn reresolve_links_naming_renamed_workspace_in_tx(
    tx: &rusqlite::Transaction<'_>,
    old_name: &str,
    new_name: &str,
) -> StoreResult<()> {
    let mut stmt = tx.prepare(
        "SELECT l.rowid, p.workspace_id, p.project_id, l.to_workspace, l.to_project, l.to_path \
         FROM links l \
         JOIN pages p ON p.id = l.from_page_id \
         WHERE l.to_project IS NOT NULL \
           AND (l.to_workspace IN (?1, ?2) \
                OR (l.to_workspace IS NULL AND l.to_project = ?3 AND ?4 IN (?1, ?2)))",
    )?;
    let rows = stmt
        .query_map(
            params![
                old_name,
                new_name,
                ai_memory_core::GLOBAL_SCOPE_PROJECT,
                ai_memory_core::DEFAULT_WORKSPACE_NAME,
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for (rowid, ws_blob, proj_blob, to_workspace, to_project, to_path) in rows {
        let source_workspace = WorkspaceId::from_slice(&ws_blob)?;
        let source_project = ProjectId::from_slice(&proj_blob)?;
        let link = LinkTarget {
            workspace: to_workspace,
            project: Some(to_project),
            path: PagePath::new(to_path)?,
            relation: None,
        };
        let resolved = latest_page_id_for_link(tx, &source_workspace, &source_project, &link)?;
        tx.execute(
            "UPDATE links SET to_page_id = ?1 WHERE rowid = ?2",
            params![resolved.as_ref().map(|id| &id.as_bytes()[..]), rowid],
        )?;
    }
    Ok(())
}

/// Rename a workspace: a `workspaces.name` UPDATE, plus re-resolving the links
/// that name the workspace in the same transaction. The on-disk dir is keyed by
/// UUID, so nothing moves. Mirrors [`rename_project`].
///
/// The `default` workspace is refused, as `validate_project_rename` refuses a
/// profile project: hook capture for a checkout without a workspace marker, the
/// global preferences scope and the profiles all find it by that name, so a
/// renamed `default` would leave them behind while the next capture recreated
/// it empty (#2811). Another workspace may still take the name when it is free.
///
/// # Errors
/// [`StoreError::InvalidWorkspaceName`] on an empty / `/`-containing name, or
/// when the workspace is `default`;
/// [`StoreError::WorkspaceNameTaken`] on a `UNIQUE(name)` collision;
/// [`StoreError::NotFound`] when the workspace vanished (race with delete).
pub fn rename_workspace(
    conn: &mut Connection,
    workspace_id: &WorkspaceId,
    new_name: &str,
) -> StoreResult<()> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return Err(StoreError::InvalidWorkspaceName(
            "workspace name must not be empty or all whitespace".into(),
        ));
    }
    if trimmed.contains('/') {
        return Err(StoreError::InvalidWorkspaceName(
            "workspace name must not contain '/'".into(),
        ));
    }
    let tx = conn.transaction()?;
    let current: String = tx
        .query_row(
            "SELECT name FROM workspaces WHERE id = ?1",
            params![workspace_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::NotFound(format!(
                "workspace id {workspace_id} no longer exists (race with delete)"
            ))
        })?;
    if current == ai_memory_core::DEFAULT_WORKSPACE_NAME {
        return Err(StoreError::InvalidWorkspaceName(format!(
            "the {current} workspace cannot be renamed: hook capture, global preferences \
             and profiles find it by that name"
        )));
    }
    let rows = tx.execute(
        "UPDATE workspaces SET name = ?1 WHERE id = ?2",
        params![trimmed, workspace_id.as_bytes()],
    );
    match rows {
        Ok(0) => Err(StoreError::NotFound(format!(
            "workspace id {workspace_id} no longer exists (race with delete)"
        ))),
        Ok(_) => {
            // A workspace-qualified link resolves by the workspace's name,
            // which changes here without changing any page id.
            reresolve_links_naming_renamed_workspace_in_tx(&tx, &current, trimmed)?;
            tx.commit()?;
            Ok(())
        }
        Err(rusqlite::Error::SqliteFailure(err, _))
            if err.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
                || err.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            Err(StoreError::WorkspaceNameTaken(trimmed.to_string()))
        }
        Err(e) => Err(StoreError::Sqlite(e)),
    }
}

/// Summary returned by [`move_project_workspace`] and exposed via
/// [`crate::writer::WriterHandle::move_project_workspace`].
#[derive(Debug, Default, Clone)]
pub struct MoveSummary {
    /// `pages` rows re-stamped (all versions, not just latest).
    pub pages_moved: u64,
    /// `sessions` rows re-stamped.
    pub sessions_moved: u64,
    /// `observations` rows re-stamped.
    pub observations_moved: u64,
    /// `handoffs` rows re-stamped.
    pub handoffs_moved: u64,
    /// `audit_log` rows re-stamped.
    pub audit_log_moved: u64,
    /// `auto_improve_runs` rows re-stamped.
    pub auto_improve_runs_moved: u64,
    /// `auto_improve_proposals` rows re-stamped.
    pub auto_improve_proposals_moved: u64,
    /// `auto_improve_rejections` rows re-stamped.
    pub auto_improve_rejections_moved: u64,
    /// `auto_improve_scheduler_state` rows re-stamped.
    pub auto_improve_scheduler_state_moved: u64,
    /// `auto_improve_scheduler_claims` rows re-stamped.
    pub auto_improve_scheduler_claims_moved: u64,
    /// Durable SessionEnd consolidation jobs re-stamped.
    pub session_consolidation_jobs_moved: u64,
    /// Managed workstreams re-stamped. Native sessions, runs, and events stay
    /// attached through `workstream_id` and need no direct update.
    pub workstreams_moved: u64,
}

/// One latest source page captured by the wiki layer for a same-workspace
/// project merge.
#[derive(Debug, Clone)]
pub struct MergeProjectPage {
    /// Source page path.
    pub path: PagePath,
    /// Latest source version observed while preparing the filesystem change.
    pub source_page_id: PageId,
    /// Latest target version at the same path, when the paths collide.
    pub target_page_id: Option<PageId>,
    /// New combined target version for a collision. `None` means the source's
    /// existing latest row becomes the target latest row unchanged.
    pub merged_page: Option<NewPage>,
}

/// Result of atomically merging one project id into another in the same
/// workspace.
#[derive(Debug, Default, Clone)]
pub struct MergeProjectSummary {
    /// All source page versions re-stamped to the target project.
    pub page_versions: u64,
    /// Source sessions re-stamped to the target project.
    pub sessions: u64,
    /// Source observations re-stamped to the target project.
    pub observations: u64,
    /// Source handoffs re-stamped to the target project.
    pub handoffs: u64,
    /// Source managed workstreams re-stamped to the target project.
    pub workstreams: u64,
    /// New combined page versions created for same-path collisions.
    pub page_conflicts: u64,
}

/// Re-stamp a project's `workspace_id` across every domain table in ONE
/// transaction, keeping the same `project_id`. This is a lossless "true move":
/// pages, sessions, observations, handoffs and supersession history all stay
/// attached to the project — unlike a copy+purge, which drops everything but
/// the latest pages.
///
/// `page_embeddings` and `links` are keyed by `page_id` (not `workspace_id`),
/// so they follow automatically with no re-stamp.
///
/// The destination workspace row MUST already exist (FK on
/// `projects.workspace_id`); the caller get-or-creates it first. A same-named
/// project already living in the destination workspace makes the `projects`
/// UPDATE violate `UNIQUE (workspace_id, name)` and the whole transaction
/// rolls back — the caller must detect that merge case and route it through
/// copy+purge instead.
pub fn move_project_workspace(
    conn: &mut Connection,
    project_id: &ProjectId,
    from_workspace: &WorkspaceId,
    to_workspace: &WorkspaceId,
) -> StoreResult<MoveSummary> {
    let tx = conn.transaction()?;

    let pid = project_id.as_bytes();
    let from = from_workspace.as_bytes();
    let to = to_workspace.as_bytes();

    // Re-stamp child tables first (they carry the denormalized workspace_id),
    // then the project row last. Order is irrelevant inside the transaction,
    // but doing projects last keeps the UNIQUE(workspace_id, name) failure —
    // the merge-collision signal — as the final, cheapest check.
    let pages_moved = tx.execute(
        "UPDATE pages SET workspace_id = ?1 WHERE project_id = ?2",
        params![&to[..], &pid[..]],
    )? as u64;
    // `page_sources` repeats its page's coordinate (V112), so it follows the
    // page; left behind, the old workspace's deletion would cascade it away.
    tx.execute(
        "UPDATE page_sources SET workspace_id = ?1 WHERE project_id = ?2",
        params![&to[..], &pid[..]],
    )?;
    let sessions_moved = tx.execute(
        "UPDATE sessions SET workspace_id = ?1 WHERE project_id = ?2",
        params![&to[..], &pid[..]],
    )? as u64;
    let observations_moved = tx.execute(
        "UPDATE observations SET workspace_id = ?1 WHERE project_id = ?2",
        params![&to[..], &pid[..]],
    )? as u64;
    let handoffs_moved = tx.execute(
        "UPDATE handoffs SET workspace_id = ?1 WHERE project_id = ?2",
        params![&to[..], &pid[..]],
    )? as u64;
    // Grants carry the workspace in their key (#708). A grant left on the old
    // workspace would point at a pair that no longer exists, and deleting that
    // workspace would cascade it away from a project that still exists.
    tx.execute(
        "UPDATE project_grants SET workspace_id = ?1 WHERE project_id = ?2",
        params![&to[..], &pid[..]],
    )?;
    let audit_log_moved = tx.execute(
        "UPDATE audit_log SET workspace_id = ?1 WHERE project_id = ?2 AND workspace_id = ?3",
        params![&to[..], &pid[..], &from[..]],
    )? as u64;
    let auto_improve_runs_moved = tx.execute(
        "UPDATE auto_improve_runs SET workspace_id = ?1 WHERE project_id = ?2 AND workspace_id = ?3",
        params![&to[..], &pid[..], &from[..]],
    )? as u64;
    let auto_improve_proposals_moved = tx.execute(
        "UPDATE auto_improve_proposals SET workspace_id = ?1 WHERE project_id = ?2 AND workspace_id = ?3",
        params![&to[..], &pid[..], &from[..]],
    )? as u64;
    let auto_improve_rejections_moved = tx.execute(
        "UPDATE auto_improve_rejections SET workspace_id = ?1 WHERE project_id = ?2 AND workspace_id = ?3",
        params![&to[..], &pid[..], &from[..]],
    )? as u64;
    let auto_improve_scheduler_state_moved = tx.execute(
        "UPDATE auto_improve_scheduler_state SET workspace_id = ?1 WHERE project_id = ?2 AND workspace_id = ?3",
        params![&to[..], &pid[..], &from[..]],
    )? as u64;
    let auto_improve_scheduler_claims_moved = tx.execute(
        "UPDATE auto_improve_scheduler_claims SET workspace_id = ?1 WHERE project_id = ?2 AND workspace_id = ?3",
        params![&to[..], &pid[..], &from[..]],
    )? as u64;
    let session_consolidation_jobs_moved = tx.execute(
        "UPDATE session_consolidation_jobs SET workspace_id = ?1 WHERE project_id = ?2 AND workspace_id = ?3",
        params![&to[..], &pid[..], &from[..]],
    )? as u64;
    let workstreams_moved = tx.execute(
        "UPDATE workstreams SET workspace_id = ?1 WHERE project_id = ?2 AND workspace_id = ?3",
        params![&to[..], &pid[..], &from[..]],
    )? as u64;
    // The remaining tables that carry the workspace beside the project id.
    // Left behind, an entity, feedback, or retrieval-history row stops
    // matching reads keyed on the new workspace (and would cascade on source
    // workspace deletion), and a purge tombstone stops matching the moved
    // project's session ids, so a purged session could be recreated.
    for table in [
        "entities",
        "page_feedback",
        "purged_sessions",
        "profile_candidates",
        "profile_entry_ledger",
        "profile_harvest_marks",
        "query_page_signals",
        "retrieval_history",
    ] {
        tx.execute(
            &format!(
                "UPDATE {table} SET workspace_id = ?1 WHERE project_id = ?2 AND workspace_id = ?3"
            ),
            params![&to[..], &pid[..], &from[..]],
        )?;
    }
    // Map-reduce consolidation checkpoints carry the workspace too, and a
    // resumed consolidation reads them under the project's new one. Rows an
    // earlier move left in any other workspace come along. A stage the
    // destination already holds for the same session and fingerprint was
    // computed from the same input, so it wins and the duplicate goes.
    tx.execute(
        "UPDATE OR IGNORE consolidation_chunk_progress SET workspace_id = ?1 \
         WHERE project_id = ?2 AND workspace_id != ?1",
        params![&to[..], &pid[..]],
    )?;
    tx.execute(
        "DELETE FROM consolidation_chunk_progress WHERE project_id = ?1 AND workspace_id != ?2",
        params![&pid[..], &to[..]],
    )?;
    // A message names the project on both ends: pending mail addressed to the
    // moved project and mail it sent, which it can still cancel.
    tx.execute(
        "UPDATE agent_messages SET to_workspace_id = ?1 \
          WHERE to_project_id = ?2 AND to_workspace_id = ?3",
        params![&to[..], &pid[..], &from[..]],
    )?;
    tx.execute(
        "UPDATE agent_messages SET from_workspace_id = ?1 \
          WHERE from_project_id = ?2 AND from_workspace_id = ?3",
        params![&to[..], &pid[..], &from[..]],
    )?;

    let projects_updated = tx.execute(
        "UPDATE projects SET workspace_id = ?1 WHERE id = ?2 AND workspace_id = ?3",
        params![&to[..], &pid[..], &from[..]],
    )?;
    if projects_updated != 1 {
        return Err(StoreError::NotFound(format!(
            "project {project_id} not found in source workspace {from_workspace}"
        )));
    }

    // The restamp above moved the pages but left their resolved cross-project
    // link edges pointing at the old workspace. Project-only edges resolve
    // against the source page's own workspace, so re-resolve them now to match
    // a clean reindex (#2264).
    reresolve_project_only_links_after_move_in_tx(&tx, from_workspace, to_workspace)?;
    reresolve_workspace_qualified_links_to_moved_project_in_tx(
        &tx,
        project_id,
        from_workspace,
        to_workspace,
    )?;

    tx.commit()?;
    Ok(MoveSummary {
        pages_moved,
        sessions_moved,
        observations_moved,
        handoffs_moved,
        audit_log_moved,
        auto_improve_runs_moved,
        auto_improve_proposals_moved,
        auto_improve_rejections_moved,
        auto_improve_scheduler_state_moved,
        auto_improve_scheduler_claims_moved,
        session_consolidation_jobs_moved,
        workstreams_moved,
    })
}

/// Merge `source_project` into `target_project` inside one workspace.
///
/// Every persisted row is either re-stamped, coalesced under its natural
/// unique key, or retained behind its page/workstream id. Page ids never
/// change, so embeddings, evidence, access rows and graph edges follow their
/// versions automatically. Same-path page collisions are represented by a
/// new target version supplied by the wiki layer; both prior histories remain
/// superseded and queryable. The source's repository identity and its derived
/// name keys move to a target that carries no identity, so identity-based
/// resolution reaches the merged project; a target that already has one keeps
/// it.
///
/// Edges keep their rows, but a target named by path or project name can now
/// reach a different page, so those are re-resolved as a clean reindex would
/// resolve them (#2727).
pub fn merge_project(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    source_project: ProjectId,
    target_project: ProjectId,
    pages: &[MergeProjectPage],
    commit: bool,
) -> StoreResult<MergeProjectSummary> {
    if source_project == target_project {
        return Err(StoreError::Duplicate(
            "source and target project must be different".into(),
        ));
    }
    let tx = conn.transaction()?;
    let ws = workspace_id.as_bytes();
    let src = source_project.as_bytes();
    let dst = target_project.as_bytes();
    for (id, label) in [(src, "source"), (dst, "target")] {
        let present: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1 AND workspace_id = ?2)",
            params![id, ws],
            |row| row.get(0),
        )?;
        if !present {
            return Err(StoreError::NotFound(format!(
                "{label} project does not exist in workspace {workspace_id}"
            )));
        }
    }

    let open_sessions: u64 = tx.query_row(
        "SELECT COUNT(*) FROM sessions WHERE project_id = ?1 AND ended_at IS NULL",
        params![src],
        |row| row.get(0),
    )?;
    if open_sessions > 0 {
        return Err(StoreError::ProjectSessionsOpen {
            count: open_sessions,
        });
    }
    let now = Timestamp::now().as_microsecond();
    let (active_runs, active_names): (u64, String) = tx.query_row(
        "SELECT COUNT(*), COALESCE(group_concat(w.name, ', '), '') \
         FROM managed_runs r JOIN workstreams w ON w.id = r.workstream_id \
         WHERE w.project_id = ?1 AND r.state = 'active' AND r.lease_expires_at > ?2",
        params![src, now],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if active_runs > 0 {
        return Err(StoreError::ManagedRunActive {
            count: active_runs,
            workstreams: active_names,
        });
    }

    let expected: std::collections::HashSet<PageId> =
        pages.iter().map(|page| page.source_page_id).collect();
    if expected.len() != pages.len() {
        return Err(StoreError::Duplicate(
            "project merge page plan contains duplicate source versions".into(),
        ));
    }
    let actual: Vec<Vec<u8>> = tx
        .prepare("SELECT id FROM pages WHERE project_id = ?1 AND is_latest = 1")?
        .query_map(params![src], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let actual: std::collections::HashSet<PageId> = actual
        .iter()
        .map(|id| PageId::from_slice(id).map_err(StoreError::from))
        .collect::<StoreResult<_>>()?;
    if actual != expected {
        return Err(StoreError::Duplicate(
            "source pages changed while the project merge was being prepared".into(),
        ));
    }
    let target_paths: Vec<String> = tx
        .prepare("SELECT path FROM pages WHERE project_id = ?1 AND is_latest = 1")?
        .query_map(params![dst], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for page in pages {
        let requested_key = ai_memory_core::portable_page_key(page.path.as_str());
        if let Some(existing) = target_paths.iter().find(|existing| {
            existing.as_str() != page.path.as_str()
                && ai_memory_core::portable_page_key(existing) == requested_key
        }) {
            return Err(StoreError::PagePathCollides {
                requested: page.path.as_str().to_owned(),
                existing: existing.clone(),
            });
        }
    }
    for page in pages {
        let source_path: Option<String> = tx
            .query_row(
                "SELECT path FROM pages WHERE id = ?1 AND project_id = ?2 AND is_latest = 1",
                params![page.source_page_id.as_bytes(), src],
                |row| row.get(0),
            )
            .optional()?;
        if source_path.as_deref() != Some(page.path.as_str()) {
            return Err(StoreError::Duplicate(format!(
                "source page plan does not match '{}'",
                page.path.as_str()
            )));
        }
        let target: Option<Vec<u8>> = tx
            .query_row(
                "SELECT id FROM pages WHERE project_id = ?1 AND path = ?2 AND is_latest = 1",
                params![dst, page.path.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        let target = target
            .as_deref()
            .map(PageId::from_slice)
            .transpose()
            .map_err(StoreError::from)?;
        if target != page.target_page_id {
            return Err(StoreError::Duplicate(format!(
                "target page '{}' changed while the project merge was being prepared",
                page.path.as_str()
            )));
        }
        if page.target_page_id.is_some() != page.merged_page.is_some() {
            return Err(StoreError::Duplicate(format!(
                "invalid collision plan for '{}'",
                page.path.as_str()
            )));
        }
        if page
            .merged_page
            .as_ref()
            .is_some_and(|merged| merged.path != page.path)
        {
            return Err(StoreError::Duplicate(format!(
                "merged page path does not match '{}'",
                page.path.as_str()
            )));
        }
    }

    // Merging must never relax either project's access or profile privacy.
    // The target identity remains canonical, but the stricter policy wins.
    tx.execute(
        "UPDATE projects SET \
           access_mode = CASE WHEN access_mode = 'restricted' OR \
             (SELECT access_mode FROM projects WHERE id = ?2) = 'restricted' \
             THEN 'restricted' ELSE 'open' END, \
           profile_contribute = min(profile_contribute, \
             (SELECT profile_contribute FROM projects WHERE id = ?2)), \
           profile_consume = min(profile_consume, \
             (SELECT profile_consume FROM projects WHERE id = ?2)) \
         WHERE id = ?1",
        params![dst, src],
    )?;

    // Retire colliding source heads first so moving the full history cannot
    // violate the target's one-latest-version-per-path index.
    for page in pages.iter().filter(|page| page.target_page_id.is_some()) {
        tx.execute(
            "UPDATE pages SET is_latest = 0, valid_to = ?2 WHERE id = ?1 AND is_latest = 1",
            params![page.source_page_id.as_bytes(), now],
        )?;
        tx.execute(
            "UPDATE entity_page_links SET superseded_at = ?2 \
             WHERE page_id = ?1 AND superseded_at IS NULL",
            params![page.source_page_id.as_bytes(), now],
        )?;
    }

    let page_versions = tx.execute(
        "UPDATE pages SET project_id = ?1 WHERE project_id = ?2",
        params![dst, src],
    )? as u64;
    let sessions = tx.execute(
        "UPDATE sessions SET project_id = ?1 WHERE project_id = ?2",
        params![dst, src],
    )? as u64;
    let observations = tx.execute(
        "UPDATE observations SET project_id = ?1 WHERE project_id = ?2",
        params![dst, src],
    )? as u64;
    let handoffs = tx.execute(
        "UPDATE handoffs SET project_id = ?1 WHERE project_id = ?2",
        params![dst, src],
    )? as u64;

    // A pending proposal's target key is unique per project. Preserve both
    // proposals by making the source one an explicit conflict before moving.
    tx.execute(
        "UPDATE auto_improve_proposals SET status = 'conflict', decided_at = ?3, \
             decision_reason = 'source project merged into another project' \
         WHERE project_id = ?1 AND status = 'pending' AND EXISTS ( \
             SELECT 1 FROM auto_improve_proposals d \
             WHERE d.project_id = ?2 AND d.status = 'pending' \
               AND d.target_path = auto_improve_proposals.target_path)",
        params![src, dst, now],
    )?;
    for table in [
        "audit_log",
        "auto_improve_runs",
        "auto_improve_proposals",
        "auto_improve_rejections",
        "auto_improve_scheduler_claims",
        "session_consolidation_jobs",
        "page_feedback",
        "page_sources",
        "purged_sessions",
        "query_page_signals",
        "retrieval_history",
    ] {
        tx.execute(
            &format!("UPDATE {table} SET project_id = ?1 WHERE project_id = ?2"),
            params![dst, src],
        )?;
    }
    // Map-reduce consolidation checkpoints follow their sessions. Left on the
    // source, the project delete below would cascade them away and the
    // resumed consolidation would repeat every completed stage. A stage the
    // target already holds for the same session and fingerprint was computed
    // from the same input, so it wins and the duplicate goes.
    tx.execute(
        "UPDATE OR IGNORE consolidation_chunk_progress SET workspace_id = ?1, project_id = ?2 \
         WHERE project_id = ?3",
        params![ws, dst, src],
    )?;
    tx.execute(
        "DELETE FROM consolidation_chunk_progress WHERE project_id = ?1",
        params![src],
    )?;

    // Coalesce singleton/project-keyed state instead of discarding either
    // side. A later watermark wins; the earliest initialization remains the
    // provenance boundary.
    tx.execute(
        "INSERT INTO auto_improve_scheduler_state \
             (workspace_id, project_id, watermark_ended_at, initialized_at, updated_at) \
         SELECT workspace_id, ?1, watermark_ended_at, initialized_at, updated_at \
         FROM auto_improve_scheduler_state WHERE project_id = ?2 \
         ON CONFLICT(workspace_id, project_id) DO UPDATE SET \
             watermark_ended_at = max(watermark_ended_at, excluded.watermark_ended_at), \
             initialized_at = min(initialized_at, excluded.initialized_at), \
             updated_at = max(updated_at, excluded.updated_at)",
        params![dst, src],
    )?;
    tx.execute(
        "DELETE FROM auto_improve_scheduler_state WHERE project_id = ?1",
        params![src],
    )?;

    tx.execute(
        "INSERT INTO project_grants (workspace_id, project_id, user_id, level, granted_by, granted_at) \
         SELECT workspace_id, ?1, user_id, level, granted_by, granted_at \
         FROM project_grants WHERE project_id = ?2 \
         ON CONFLICT(workspace_id, project_id, user_id) DO UPDATE SET \
           level = CASE WHEN level = 'write' OR excluded.level = 'write' THEN 'write' ELSE 'read' END, \
           granted_at = min(granted_at, excluded.granted_at)",
        params![dst, src],
    )?;
    tx.execute(
        "DELETE FROM project_grants WHERE project_id = ?1",
        params![src],
    )?;

    // Same-name entities become one noun while every page edge survives.
    let duplicate_entities: Vec<(Vec<u8>, Vec<u8>)> = tx
        .prepare(
            "SELECT s.id, d.id FROM entities s JOIN entities d \
             ON d.workspace_id = s.workspace_id AND d.project_id = ?2 AND d.name = s.name \
             WHERE s.project_id = ?1",
        )?
        .query_map(params![src, dst], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (source_entity, target_entity) in duplicate_entities {
        tx.execute(
            "INSERT OR IGNORE INTO entity_page_links (entity_id, page_id, valid_from, superseded_at) \
             SELECT ?1, page_id, valid_from, superseded_at FROM entity_page_links WHERE entity_id = ?2",
            params![target_entity, source_entity],
        )?;
        tx.execute("DELETE FROM entities WHERE id = ?1", params![source_entity])?;
    }
    tx.execute(
        "UPDATE entities SET project_id = ?1 WHERE project_id = ?2",
        params![dst, src],
    )?;

    // Keep every colliding workstream by giving only the source stream a
    // deterministic disambiguator before the coordinate update.
    tx.execute(
        "UPDATE workstreams SET name = name || '-from-' || lower(hex(?1)) \
             || '-' || lower(hex(id)) \
         WHERE project_id = ?1 AND EXISTS (SELECT 1 FROM workstreams d \
           WHERE d.project_id = ?2 \
             AND d.repo_fingerprint = workstreams.repo_fingerprint \
             AND d.worktree_fingerprint = workstreams.worktree_fingerprint \
             AND d.name = workstreams.name)",
        params![src, dst],
    )?;
    let workstreams = tx.execute(
        "UPDATE workstreams SET project_id = ?1 WHERE project_id = ?2",
        params![dst, src],
    )? as u64;

    // Candidate identity is evidence identity. Preserve a collision by
    // qualifying the source reference before moving it.
    tx.execute(
        "UPDATE profile_candidates SET source_ref = source_ref || '#merged-' || lower(substr(hex(id), 1, 8)) \
         WHERE project_id = ?1 AND EXISTS (SELECT 1 FROM profile_candidates d \
           WHERE d.project_id = ?2 \
             AND d.source_kind = profile_candidates.source_kind \
             AND d.source_ref = profile_candidates.source_ref \
             AND d.topic_key = profile_candidates.topic_key)",
        params![src, dst],
    )?;
    tx.execute(
        "UPDATE profile_candidates SET project_id = ?1 WHERE project_id = ?2",
        params![dst, src],
    )?;
    tx.execute(
        "INSERT INTO profile_entry_ledger (workspace_id, project_id, path, topic_key, written_at) \
         SELECT workspace_id, ?1, path, topic_key, written_at FROM profile_entry_ledger WHERE project_id = ?2 \
         ON CONFLICT(workspace_id, project_id, path) DO UPDATE SET \
           topic_key = CASE WHEN excluded.written_at > written_at THEN excluded.topic_key ELSE topic_key END, \
           written_at = max(written_at, excluded.written_at)",
        params![dst, src],
    )?;
    tx.execute(
        "DELETE FROM profile_entry_ledger WHERE project_id = ?1",
        params![src],
    )?;
    tx.execute(
        "INSERT INTO profile_harvest_marks (workspace_id, project_id, observations_until, pages_until) \
         SELECT workspace_id, ?1, observations_until, pages_until FROM profile_harvest_marks WHERE project_id = ?2 \
         ON CONFLICT(workspace_id, project_id) DO UPDATE SET \
           observations_until = max(observations_until, excluded.observations_until), \
           pages_until = max(pages_until, excluded.pages_until)",
        params![dst, src],
    )?;
    tx.execute(
        "DELETE FROM profile_harvest_marks WHERE project_id = ?1",
        params![src],
    )?;
    tx.execute(
        "INSERT INTO ingest_keys ( \
             project_id, key, seen_at, completed_at, session_id, \
             agent_kind, observation_kind, event_identity, recovery_retained \
         ) \
         SELECT ?1, key, seen_at, completed_at, session_id, \
                agent_kind, observation_kind, event_identity, recovery_retained \
         FROM ingest_keys WHERE project_id = ?2 \
         ON CONFLICT(project_id, key) DO UPDATE SET \
           seen_at = max(seen_at, excluded.seen_at), \
           completed_at = CASE \
             WHEN completed_at IS NULL THEN excluded.completed_at \
             WHEN excluded.completed_at IS NULL THEN completed_at \
             ELSE max(completed_at, excluded.completed_at) END, \
           session_id = COALESCE(session_id, excluded.session_id), \
           agent_kind = COALESCE(agent_kind, excluded.agent_kind), \
           observation_kind = COALESCE(observation_kind, excluded.observation_kind), \
           event_identity = COALESCE(event_identity, excluded.event_identity), \
           recovery_retained = max(recovery_retained, excluded.recovery_retained)",
        params![dst, src],
    )?;
    tx.execute(
        "DELETE FROM ingest_keys WHERE project_id = ?1",
        params![src],
    )?;

    tx.execute(
        "UPDATE agent_messages SET from_project_id = ?1 WHERE from_project_id = ?2",
        params![dst, src],
    )?;
    tx.execute(
        "UPDATE agent_messages SET to_project_id = ?1 WHERE to_project_id = ?2",
        params![dst, src],
    )?;

    let mut page_conflicts = 0u64;
    for page in pages {
        if let Some(merged) = &page.merged_page {
            if merged.workspace_id != workspace_id || merged.project_id != target_project {
                return Err(StoreError::Duplicate(format!(
                    "merged page '{}' targets the wrong scope",
                    page.path.as_str()
                )));
            }
            let created_at: i64 = tx.query_row(
                "SELECT min(created_at) FROM pages WHERE project_id = ?1 AND path = ?2",
                params![dst, page.path.as_str()],
                |row| row.get(0),
            )?;
            // The merged body carries the source head's text after the
            // target's, so it must not inherit the target head's trust class
            // alone: it takes the less trusted of the two heads (#2164).
            let mut merged = merged.clone();
            if has_trust_class_column(&tx, "pages") {
                let rank: Option<i64> = tx.query_row(
                    "SELECT MIN(CASE trust_class \
                         WHEN 'tool_result' THEN 0 \
                         WHEN 'model_generated' THEN 1 \
                         ELSE 2 \
                     END) \
                     FROM pages WHERE id IN (?1, ?2)",
                    params![
                        page.source_page_id.as_bytes(),
                        page.target_page_id.as_ref().map(PageId::as_bytes),
                    ],
                    |row| row.get(0),
                )?;
                let heads = rank.map(trust_class_from_rank);
                merged.trust_class =
                    TrustClass::least_trusted_of(heads.into_iter().chain(merged.trust_class));
            }
            let merged_id = upsert_page_in_tx(&tx, &merged, now, false)?;
            tx.execute(
                "UPDATE pages SET created_at = ?2 WHERE id = ?1",
                params![merged_id.as_bytes(), created_at],
            )?;
            tx.execute(
                "INSERT INTO page_feedback \
                 (id, page_id, workspace_id, project_id, kind, reason, salience_after, created_at) \
                 VALUES (?1, ?2, ?3, ?4, 'stale', ?5, 1.0, ?6)",
                params![
                    uuid::Uuid::now_v7().as_bytes(),
                    merged_id.as_bytes(),
                    ws,
                    dst,
                    format!("merged from source project {source_project}"),
                    now,
                ],
            )?;
            page_conflicts += 1;
        }
    }

    // No link row moved with the pages, but their literal coordinates now
    // reach different pages: re-resolve them as a clean reindex would.
    reresolve_links_after_merge_in_tx(&tx, &workspace_id, &source_project, &target_project)?;

    audit_with_detail(
        &tx,
        "merge_project",
        Some(ws),
        Some(dst),
        None,
        None,
        now,
        &serde_json::json!({"source_project_id": source_project.to_string()}).to_string(),
    )?;

    // The repository identity routes a checkout's captures and managed runs
    // to its project, and it lives on the row deleted below. Dropped with the
    // source, nothing resolves that checkout to the merged project and its
    // next capture can open a new one beside it (#2156). Read it now and hand
    // it over once the unique identity index is free.
    let source_identity: Option<(String, String, String, String)> = tx
        .query_row(
            "SELECT identity, identity_source, canonical_name, legacy_name \
             FROM projects WHERE id = ?1 AND workspace_id = ?2",
            params![src, ws],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;

    let deleted = tx.execute(
        "DELETE FROM projects WHERE id = ?1 AND workspace_id = ?2",
        params![src, ws],
    )?;
    if deleted != 1 {
        return Err(StoreError::NotFound(
            "source project disappeared during merge".into(),
        ));
    }
    // An identity already on the target is never overwritten, the rule
    // `adopt_project_identity` follows: one project routes one repository.
    if let Some((identity, identity_source, canonical_name, legacy_name)) = source_identity
        && !identity.is_empty()
    {
        tx.execute(
            "UPDATE projects SET identity = ?1, identity_source = ?2, \
             canonical_name = ?3, legacy_name = ?4 \
             WHERE id = ?5 AND workspace_id = ?6 AND identity = ''",
            params![
                identity,
                identity_source,
                canonical_name,
                legacy_name,
                dst,
                ws,
            ],
        )?;
    }
    if commit {
        tx.commit()?;
    } else {
        tx.rollback()?;
    }
    Ok(MergeProjectSummary {
        page_versions,
        sessions,
        observations,
        handoffs,
        workstreams,
        page_conflicts,
    })
}

/// How [`move_session`] treats the session's consolidated wiki page
/// (`sessions/<session_id>.md`) when the session changes scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PagesMode {
    /// Re-stamp every version of the page into the destination scope so the
    /// curated page and its supersession history follow the session. Fails
    /// with [`StoreError::PagePathTaken`] when the destination already holds
    /// a latest page at that path.
    #[default]
    Move,
    /// Leave the rows in the source scope but clear `is_latest` (and the
    /// session's `summary_page_id` when it pointed at them), so the next
    /// consolidation of the session writes a fresh page in the destination.
    Regenerate,
}

/// One scope a move drained observations out of, and how many.
///
/// A move matches dependent rows by session id alone, so it gathers rows from
/// EVERY scope they landed in — not just the one the caller named as the
/// source. That is deliberate (it is what repairs a session scattered by
/// pre-sticky mid-session routing), but it is not cleanly reversible: moving
/// back sends every row to one scope, and the original per-row attribution is
/// gone. So the caller is told which scopes it is about to drain, by name,
/// before it commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveSessionSourceScope {
    /// Workspace the rows are currently stamped with.
    pub workspace_id: WorkspaceId,
    /// Project the rows are currently stamped with.
    pub project_id: ProjectId,
    /// Workspace name, resolved for the operator-facing report.
    pub workspace_name: String,
    /// Project name, resolved for the operator-facing report.
    pub project_name: String,
    /// Observations of this session currently in that scope.
    pub observations: u64,
}

/// Summary returned by [`move_session`] and exposed via
/// [`crate::writer::WriterHandle::move_session`]. Populated identically for a
/// dry run (`commit = false`), whose transaction is rolled back after counting.
#[derive(Debug, Clone)]
pub struct MoveSessionSummary {
    /// Whether the `sessions` row changed scope. `false` when the row already
    /// sat in the target scope: the call is then a "re-home" that only
    /// re-stamps the session's rows still lying in other scopes, and every
    /// count says how many of those there were (all zero when none).
    pub session_moved: bool,
    /// `observations` rows re-stamped: every row of the session that was
    /// outside the target scope, including any that landed outside the
    /// session row's own scope. Rows already in the target are not counted.
    pub observations: u64,
    /// `handoffs` rows re-stamped (`from_session_id` = the session).
    pub handoffs: u64,
    /// `session_consolidation_jobs` rows re-stamped.
    pub consolidation_jobs: u64,
    /// `auto_improve_runs` rows re-stamped.
    pub auto_improve_runs: u64,
    /// `auto_improve_scheduler_claims` rows re-stamped.
    pub auto_improve_claims: u64,
    /// `pages` rows (all versions) re-stamped under [`PagesMode::Move`].
    pub page_versions_moved: u64,
    /// `pages` rows whose `is_latest` was cleared under
    /// [`PagesMode::Regenerate`].
    pub pages_regenerated: u64,
    /// The session page path when the source scope held at least one version
    /// of it, so the caller can move or retire the on-disk file too.
    pub page_path: Option<String>,
    /// `pages` versions of `sessions/<id>.md` sitting in the target scope
    /// once the call is done (moved there now or already there before), so
    /// a caller can tell "nothing to move" from "no page anywhere".
    pub page_versions_in_target: u64,
    /// Scope the session was read from.
    pub from_workspace: WorkspaceId,
    /// Scope the session was read from.
    pub from_project: ProjectId,
    /// Scope the session now belongs to.
    pub to_workspace: WorkspaceId,
    /// Scope the session now belongs to.
    pub to_project: ProjectId,
    /// The session's recorded working directory, left untouched by the move
    /// (historical truth; the caller may warn when it no longer matches the
    /// destination project).
    pub cwd: Option<String>,
    /// Scopes holding observations of this session that are NOT the target,
    /// with their counts, newest-largest first. More than one entry means the
    /// move will drain a project the caller did not name; an empty list means
    /// everything already sits in the target.
    pub source_scopes: Vec<MoveSessionSourceScope>,
}

/// Re-stamp one session and every row that hangs off it (`observations`,
/// `handoffs` it produced, its consolidation jobs, auto-improve runs,
/// scheduler claim, profile prompt candidates, and ingest keys) into
/// `(target_workspace, target_project)` in ONE transaction, plus its
/// `sessions/<session_id>.md` page per `pages` (along with its
/// `page_feedback`, `query_page_signals`, and `entity_page_links` when moving
/// pages).
///
/// Dependent rows are matched by session id alone, so a hybrid session whose
/// events were scattered over other scopes (mid-session routing before the
/// sticky mode) is gathered whole; only rows not already in the target are
/// touched and counted.
///
/// A target equal to the session row's own scope is a **re-home**: the row
/// stays put (`session_moved = false`) and the same sweep re-stamps every
/// dependent row still lying in any other scope; a session with nothing
/// outside the target reports zero counts (not an error). Its page rows are
/// then handled wherever they sit outside the target: under
/// [`PagesMode::Move`] they are re-stamped (refused with
/// [`StoreError::PagePathTaken`] when the target already holds a latest page
/// or more than one outside scope does), under [`PagesMode::Regenerate`]
/// their latest rows are retired. In a real move the page rows handled are
/// those of the source scope, as before.
///
/// `commit = false` performs the same work and rolls the transaction back
/// before returning, so the summary is an exact dry run. `author_id` is the
/// operator recorded on the `audit_log` row, as in [`rename_project`].
///
/// The `workspace_id`/`project_id` pairing triggers only guard INSERT, so the
/// target pair is validated against `projects` here before any UPDATE runs.
///
/// # Errors
/// - [`StoreError::NotFound`] when the session or the target project (in the
///   target workspace) does not exist.
/// - [`StoreError::PagePathTaken`] under [`PagesMode::Move`] when the target
///   scope already has a latest page at the session page path.
/// - [`StoreError::Sqlite`] on any other SQL failure.
pub fn move_session(
    conn: &mut Connection,
    session_id: SessionId,
    target_workspace: WorkspaceId,
    target_project: ProjectId,
    pages: PagesMode,
    author_id: Option<ai_memory_core::UserId>,
    commit: bool,
) -> StoreResult<MoveSessionSummary> {
    let tx = conn.transaction()?;

    let sid = session_id.as_bytes();
    let row = tx
        .query_row(
            "SELECT workspace_id, project_id, cwd FROM sessions WHERE id = ?1",
            params![&sid[..]],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((from_ws, from_proj, cwd)) = row else {
        return Err(StoreError::NotFound(format!(
            "session {session_id} not found"
        )));
    };
    let from_workspace = WorkspaceId::from_slice(&from_ws)?;
    let from_project = ProjectId::from_slice(&from_proj)?;

    let mut summary = MoveSessionSummary {
        session_moved: false,
        observations: 0,
        handoffs: 0,
        consolidation_jobs: 0,
        auto_improve_runs: 0,
        auto_improve_claims: 0,
        page_versions_moved: 0,
        pages_regenerated: 0,
        page_path: None,
        page_versions_in_target: 0,
        from_workspace,
        from_project,
        to_workspace: target_workspace,
        to_project: target_project,
        cwd,
        source_scopes: Vec::new(),
    };
    let rehome = from_workspace == target_workspace && from_project == target_project;

    let to_ws = target_workspace.as_bytes();
    let to_proj = target_project.as_bytes();
    let target_exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM projects WHERE id = ?1 AND workspace_id = ?2",
            params![&to_proj[..], &to_ws[..]],
            |row| row.get(0),
        )
        .optional()?;
    if target_exists.is_none() {
        return Err(StoreError::NotFound(format!(
            "project {target_project} not found in workspace {target_workspace}"
        )));
    }

    if !rehome {
        let sessions_updated = tx.execute(
            "UPDATE sessions SET workspace_id = ?1, project_id = ?2 WHERE id = ?3",
            params![&to_ws[..], &to_proj[..], &sid[..]],
        )?;
        summary.session_moved = sessions_updated == 1;
    }
    // Which scopes this move is about to drain, resolved to names BEFORE the
    // re-stamp moves the rows. A move gathers by session id alone, so it can
    // empty a project the caller never named; the operator sees that in the
    // dry run rather than discovering it afterwards, when the original
    // attribution is no longer recoverable.
    {
        let mut stmt = tx.prepare(
            "SELECT o.workspace_id, o.project_id, w.name, p.name, COUNT(*) \
             FROM observations o \
             JOIN workspaces w ON w.id = o.workspace_id \
             JOIN projects p ON p.id = o.project_id \
             WHERE o.session_id = ?1 AND NOT (o.workspace_id = ?2 AND o.project_id = ?3) \
             GROUP BY o.workspace_id, o.project_id \
             ORDER BY COUNT(*) DESC",
        )?;
        let rows = stmt.query_map(params![&sid[..], &to_ws[..], &to_proj[..]], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        for row in rows {
            let (ws_bytes, proj_bytes, workspace_name, project_name, count) = row?;
            summary.source_scopes.push(MoveSessionSourceScope {
                workspace_id: WorkspaceId::from_slice(&ws_bytes)?,
                project_id: ProjectId::from_slice(&proj_bytes)?,
                workspace_name,
                project_name,
                observations: u64::try_from(count).unwrap_or(0),
            });
        }
    }

    // Every dependent row of the session not already in the target, whatever
    // scope it lies in. Fires `observations_fts_au` per observation row
    // (delete + reinsert of the same text); the FTS index stays consistent
    // inside this transaction.
    let restamp = |table: &str, session_col: &str| -> StoreResult<u64> {
        Ok(tx.execute(
            &format!(
                "UPDATE {table} SET workspace_id = ?1, project_id = ?2 \
                 WHERE {session_col} = ?3 \
                   AND NOT (workspace_id = ?1 AND project_id = ?2)"
            ),
            params![&to_ws[..], &to_proj[..], &sid[..]],
        )? as u64)
    };
    summary.observations = restamp("observations", "session_id")?;
    summary.handoffs = restamp("handoffs", "from_session_id")?;
    summary.consolidation_jobs = restamp("session_consolidation_jobs", "session_id")?;
    summary.auto_improve_runs = restamp("auto_improve_runs", "session_id")?;
    summary.auto_improve_claims = restamp("auto_improve_scheduler_claims", "session_id")?;
    restamp("retrieval_history", "session_id")?;

    // Profile evidence harvested from this session's prompts, keyed by
    // `session:<id>`. Re-stamped so later convergence attributes the
    // statements to the target project, and a subsequent purge of the
    // source project does not delete them via CASCADE.
    let session_ref = format!("session:{session_id}");
    tx.execute(
        "UPDATE OR IGNORE profile_candidates SET workspace_id = ?1, project_id = ?2 \
         WHERE source_kind = 'prompt' AND source_ref = ?3 \
           AND NOT (workspace_id = ?1 AND project_id = ?2)",
        params![&to_ws[..], &to_proj[..], session_ref.as_str()],
    )?;
    tx.execute(
        "DELETE FROM profile_candidates \
         WHERE source_kind = 'prompt' AND source_ref = ?1 \
           AND NOT (workspace_id = ?2 AND project_id = ?3)",
        params![session_ref.as_str(), &to_ws[..], &to_proj[..]],
    )?;

    // Ingest idempotency and recovery keys tied to the session.
    tx.execute(
        "UPDATE OR IGNORE ingest_keys SET project_id = ?1 \
         WHERE session_id = ?2 AND project_id != ?1",
        params![&to_proj[..], &sid[..]],
    )?;
    tx.execute(
        "DELETE FROM ingest_keys \
         WHERE session_id = ?1 AND project_id != ?2",
        params![&sid[..], &to_proj[..]],
    )?;

    // Map-reduce consolidation checkpoints. A resumed consolidation reads
    // them under the session's new scope, and its publish prunes them there.
    // A stage the target already holds under the same fingerprint (left by
    // an earlier move) was computed from the same input, so it wins and the
    // duplicate goes.
    tx.execute(
        "UPDATE OR IGNORE consolidation_chunk_progress SET workspace_id = ?1, project_id = ?2 \
         WHERE session_id = ?3 AND NOT (workspace_id = ?1 AND project_id = ?2)",
        params![&to_ws[..], &to_proj[..], &sid[..]],
    )?;
    tx.execute(
        "DELETE FROM consolidation_chunk_progress \
         WHERE session_id = ?1 AND NOT (workspace_id = ?2 AND project_id = ?3)",
        params![&sid[..], &to_ws[..], &to_proj[..]],
    )?;

    // Page rows to handle: the source scope's in a real move; in a re-home,
    // any scope other than the target (the source IS the target).
    let page_path = format!("sessions/{session_id}.md");
    let page_scope_sql = if rehome {
        "NOT (workspace_id = ?1 AND project_id = ?2)"
    } else {
        "workspace_id = ?1 AND project_id = ?2"
    };
    let page_scope_params = if rehome {
        (&to_ws[..], &to_proj[..])
    } else {
        (&from_ws[..], &from_proj[..])
    };
    let (candidate_versions, candidate_latest): (i64, i64) = tx.query_row(
        &format!(
            "SELECT COUNT(*), COALESCE(SUM(is_latest), 0) FROM pages \
             WHERE {page_scope_sql} AND path = ?3"
        ),
        params![page_scope_params.0, page_scope_params.1, page_path.as_str()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut moved_page_ids: Vec<Vec<u8>> = Vec::new();
    if candidate_versions > 0 {
        match pages {
            PagesMode::Move => {
                let taken: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM pages \
                         WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 \
                           AND is_latest = 1",
                        params![&to_ws[..], &to_proj[..], page_path.as_str()],
                        |row| row.get(0),
                    )
                    .optional()?;
                // Two latest rows cannot share the path in the target
                // (`idx_pages_latest_path`): a re-home that finds latest
                // rows in more than one outside scope is a collision too.
                if taken.is_some() || candidate_latest > 1 {
                    return Err(StoreError::PagePathTaken { path: page_path });
                }
                moved_page_ids = tx
                    .prepare(&format!(
                        "SELECT id FROM pages WHERE {page_scope_sql} AND path = ?3"
                    ))?
                    .query_map(
                        params![page_scope_params.0, page_scope_params.1, page_path.as_str()],
                        |row| row.get(0),
                    )?
                    .collect::<Result<_, _>>()?;
                // The moved versions' `page_sources` rows repeat the page
                // coordinate (V112); re-stamp them first, while the pages
                // can still be found under the scope they are leaving.
                tx.execute(
                    &format!(
                        "UPDATE page_sources SET workspace_id = ?4, project_id = ?5 \
                         WHERE page_id IN ( \
                             SELECT id FROM pages WHERE {page_scope_sql} AND path = ?3)"
                    ),
                    params![
                        page_scope_params.0,
                        page_scope_params.1,
                        page_path.as_str(),
                        &to_ws[..],
                        &to_proj[..],
                    ],
                )?;
                summary.page_versions_moved = tx.execute(
                    &format!(
                        "UPDATE pages SET workspace_id = ?4, project_id = ?5 \
                         WHERE {page_scope_sql} AND path = ?3"
                    ),
                    params![
                        page_scope_params.0,
                        page_scope_params.1,
                        page_path.as_str(),
                        &to_ws[..],
                        &to_proj[..],
                    ],
                )? as u64;
            }
            PagesMode::Regenerate => {
                // Close the retiring page's entity windows first (the
                // predicate needs is_latest = 1, flipped just below); the
                // page-grain window closes with the flip, same instant
                // (issue #656).
                let retire_at = Timestamp::now().as_microsecond();
                tx.execute(
                    &format!(
                        "UPDATE entity_page_links SET superseded_at = ?4 \
                         WHERE superseded_at IS NULL AND page_id IN ( \
                             SELECT id FROM pages \
                             WHERE {page_scope_sql} AND path = ?3 AND is_latest = 1)"
                    ),
                    params![
                        page_scope_params.0,
                        page_scope_params.1,
                        page_path.as_str(),
                        retire_at,
                    ],
                )?;
                summary.pages_regenerated = tx.execute(
                    &format!(
                        "UPDATE pages SET is_latest = 0, valid_to = ?4 \
                         WHERE {page_scope_sql} AND path = ?3 AND is_latest = 1"
                    ),
                    params![
                        page_scope_params.0,
                        page_scope_params.1,
                        page_path.as_str(),
                        retire_at
                    ],
                )? as u64;
                // The session's summary pointer targeted the page just
                // retired; the next consolidation sets it again.
                tx.execute(
                    &format!(
                        "UPDATE sessions SET summary_page_id = NULL \
                         WHERE id = ?4 AND summary_page_id IN ( \
                             SELECT id FROM pages WHERE {page_scope_sql} AND path = ?3)"
                    ),
                    params![
                        page_scope_params.0,
                        page_scope_params.1,
                        page_path.as_str(),
                        &sid[..],
                    ],
                )?;
            }
        }
        summary.page_path = Some(page_path.clone());
    }
    if matches!(pages, PagesMode::Move) {
        migrate_moved_page_metadata(&tx, &page_path, &to_ws[..], &to_proj[..])?;
        reresolve_links_after_session_page_move_in_tx(&tx, &moved_page_ids, &page_path)?;
    }
    summary.page_versions_in_target = tx.query_row(
        "SELECT COUNT(*) FROM pages WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3",
        params![&to_ws[..], &to_proj[..], page_path.as_str()],
        |row| row.get::<_, i64>(0),
    )? as u64;

    audit(
        &tx,
        "move_session",
        Some(to_ws),
        Some(to_proj),
        None,
        author_id.as_ref().map(ai_memory_core::UserId::as_bytes),
        Timestamp::now().as_microsecond(),
    )?;

    if commit {
        tx.commit()?;
    } else {
        tx.rollback()?;
    }
    Ok(summary)
}

struct MismatchedEntityLink {
    entity_id: Vec<u8>,
    name: String,
    created_at: i64,
    valid_from: Option<i64>,
    superseded_at: Option<i64>,
}

/// Re-stamp `page_feedback`, `query_page_signals`, and `entity_page_links`
/// for all `sessions/<id>.md` versions now residing in `(to_ws, to_proj)`.
fn migrate_moved_page_metadata(
    tx: &rusqlite::Transaction<'_>,
    page_path: &str,
    to_ws: &[u8],
    to_proj: &[u8],
) -> StoreResult<()> {
    let target_page_ids: Vec<Vec<u8>> = tx
        .prepare(
            "SELECT id FROM pages \
             WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3",
        )?
        .query_map(params![to_ws, to_proj, page_path], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for page_id in target_page_ids {
        tx.execute(
            "UPDATE page_feedback SET workspace_id = ?1, project_id = ?2 \
             WHERE page_id = ?3 AND NOT (workspace_id = ?1 AND project_id = ?2)",
            params![to_ws, to_proj, &page_id[..]],
        )?;
        tx.execute(
            "UPDATE OR IGNORE query_page_signals SET workspace_id = ?1, project_id = ?2 \
             WHERE page_id = ?3 AND NOT (workspace_id = ?1 AND project_id = ?2)",
            params![to_ws, to_proj, &page_id[..]],
        )?;
        tx.execute(
            "DELETE FROM query_page_signals \
             WHERE page_id = ?1 AND NOT (workspace_id = ?2 AND project_id = ?3)",
            params![&page_id[..], to_ws, to_proj],
        )?;
        let old_links: Vec<MismatchedEntityLink> = tx
            .prepare(
                "SELECT e.id, e.name, e.created_at, l.valid_from, l.superseded_at \
                 FROM entity_page_links l \
                 JOIN entities e ON e.id = l.entity_id \
                 WHERE l.page_id = ?1 \
                   AND NOT (e.workspace_id = ?2 AND e.project_id = ?3)",
            )?
            .query_map(params![&page_id[..], to_ws, to_proj], |row| {
                Ok(MismatchedEntityLink {
                    entity_id: row.get(0)?,
                    name: row.get(1)?,
                    created_at: row.get(2)?,
                    valid_from: row.get(3)?,
                    superseded_at: row.get(4)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        for link in old_links {
            let new_entity_id = EntityId::new();
            let name = link.name.as_str();
            let target_entity_id: Vec<u8> = tx.query_row(
                "INSERT INTO entities (id, workspace_id, project_id, name, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT (workspace_id, project_id, name) \
                 DO UPDATE SET name = excluded.name \
                 RETURNING id",
                params![
                    new_entity_id.as_bytes(),
                    to_ws,
                    to_proj,
                    name,
                    link.created_at
                ],
                |row| row.get(0),
            )?;
            tx.execute(
                "INSERT INTO entity_page_links \
                     (entity_id, page_id, valid_from, superseded_at) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (entity_id, page_id) DO NOTHING",
                params![
                    target_entity_id,
                    &page_id[..],
                    link.valid_from,
                    link.superseded_at
                ],
            )?;
            tx.execute(
                "DELETE FROM entity_page_links WHERE entity_id = ?1 AND page_id = ?2",
                params![&link.entity_id[..], &page_id[..]],
            )?;
            tx.execute(
                "DELETE FROM entities \
                 WHERE id = ?1 \
                   AND NOT EXISTS ( \
                       SELECT 1 FROM entity_page_links l WHERE l.entity_id = entities.id \
                   )",
                params![&link.entity_id[..]],
            )?;
        }
    }
    Ok(())
}

/// Re-resolve outgoing bare/project-only links from moved `sessions/<id>.md`
/// versions and every incoming bare or scoped link targeting `page_path`, so
/// `move_session(..., PagesMode::Move)` leaves the live `links` graph identical
/// to a clean `Wiki::reindex_all`.
fn reresolve_links_after_session_page_move_in_tx(
    tx: &rusqlite::Transaction<'_>,
    moved_page_ids: &[Vec<u8>],
    page_path: &str,
) -> StoreResult<()> {
    if moved_page_ids.is_empty() {
        return Ok(());
    }
    let placeholders = vec!["?"; moved_page_ids.len()].join(", ");
    let sql = format!(
        "SELECT l.rowid, p.workspace_id, p.project_id, l.to_workspace, l.to_project, l.to_path \
         FROM links l \
         JOIN pages p ON p.id = l.from_page_id \
         WHERE (l.from_page_id IN ({placeholders}) \
                AND (l.to_project IS NULL OR l.to_workspace IS NULL)) \
            OR l.to_path = ?"
    );
    let mut bound: Vec<rusqlite::types::Value> = moved_page_ids
        .iter()
        .map(|id| rusqlite::types::Value::Blob(id.clone()))
        .collect();
    bound.push(rusqlite::types::Value::Text(page_path.to_owned()));

    let mut stmt = tx.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bound.iter()), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for (rowid, ws_blob, proj_blob, to_workspace, to_project, to_path) in rows {
        let from_workspace = WorkspaceId::from_slice(&ws_blob)?;
        let from_project = ProjectId::from_slice(&proj_blob)?;
        let link = LinkTarget {
            workspace: to_workspace,
            project: to_project,
            path: PagePath::new(to_path)?,
            relation: None,
        };
        let resolved = latest_page_id_for_link(tx, &from_workspace, &from_project, &link)?;
        tx.execute(
            "UPDATE links SET to_page_id = ?1 WHERE rowid = ?2",
            params![resolved.as_ref().map(|id| &id.as_bytes()[..]), rowid],
        )?;
    }
    Ok(())
}

/// Remove embedding rows in a workspace/project scope whose `(provider, model, dim)`
/// does not match the configured triple, plus rows tied to superseded pages.
pub fn delete_stale_page_embeddings(
    conn: &mut Connection,
    workspace_id: &WorkspaceId,
    project_id: Option<&ProjectId>,
    provider: &str,
    model: &str,
    dim: u32,
) -> StoreResult<u64> {
    let tx = conn.transaction()?;
    let (n, orphans) = if let Some(project_id) = project_id {
        let n = tx.execute(
            "DELETE FROM page_embeddings \
             WHERE page_id IN (\
                SELECT id FROM pages \
                WHERE workspace_id = ?1 AND project_id = ?2 AND is_latest = 1\
             ) \
               AND NOT (provider = ?3 AND model = ?4 AND dim = CAST(?5 AS INTEGER))",
            params![
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                provider,
                model,
                dim
            ],
        )?;
        let orphans = tx.execute(
            "DELETE FROM page_embeddings \
             WHERE page_id IN (\
                SELECT id FROM pages \
                WHERE workspace_id = ?1 AND project_id = ?2 AND is_latest = 0\
             )",
            params![workspace_id.as_bytes(), project_id.as_bytes()],
        )?;
        (n, orphans)
    } else {
        let n = tx.execute(
            "DELETE FROM page_embeddings \
             WHERE page_id IN (\
                SELECT id FROM pages \
                WHERE workspace_id = ?1 AND is_latest = 1\
             ) \
               AND NOT (provider = ?2 AND model = ?3 AND dim = CAST(?4 AS INTEGER))",
            params![workspace_id.as_bytes(), provider, model, dim],
        )?;
        let orphans = tx.execute(
            "DELETE FROM page_embeddings \
             WHERE page_id IN (\
                SELECT id FROM pages \
                WHERE workspace_id = ?1 AND is_latest = 0\
             )",
            params![workspace_id.as_bytes()],
        )?;
        (n, orphans)
    };
    tx.commit()?;
    Ok(u64::try_from(n.saturating_add(orphans)).unwrap_or(0))
}

#[cfg(test)]
pub(crate) mod tests {
    //! Focused unit tests for the load-bearing mutating SQL paths.
    //!
    //! `Store::open` exercises these incidentally through
    //! integration tests, but specific edges — supersession on body
    //! change, no-op on identical body, handoff state transitions,
    //! end_session summary linkage, embedding PK-replacement —
    //! deserve direct coverage so a regression surfaces with a
    //! one-line diff instead of a cascading e2e failure.
    use super::*;
    use ai_memory_core::{
        FeedbackKind, LinkTarget, NewHandoff, NewPage, NewSession, PageEvidence, PageEvidenceKind,
        PagePath, ProjectId, Tier, UserId, WorkspaceId,
    };
    use rusqlite::Connection;
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    #[derive(Clone, Default)]
    struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

    struct CapturedLogWriter(Arc<Mutex<Vec<u8>>>);

    static WARNING_CAPTURE_LOCK: Mutex<()> = Mutex::new(());

    impl Write for CapturedLogWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
        type Writer = CapturedLogWriter;

        fn make_writer(&'a self) -> Self::Writer {
            CapturedLogWriter(Arc::clone(&self.0))
        }
    }

    /// A subscriber that exists only to be counted (#558).
    ///
    /// `tracing` resolves a callsite's interest **once**, on first execution,
    /// and caches the answer process-globally. While only one `Dispatch` is
    /// alive — which `WARNING_CAPTURE_LOCK` guarantees, since it serialises the
    /// captures — `tracing-core` takes a fast path that resolves that answer
    /// from the *registering thread's own* default subscriber
    /// (`callsite.rs`: `if has_just_one { … dispatcher::get_default(f) }`).
    /// A thread without one resolves to `Interest::never()`, and every later
    /// capture of that callsite goes blind.
    ///
    /// Keeping a second `Dispatch` alive for the life of the test binary
    /// defeats that: with more than one registered, resolution consults every
    /// live dispatcher instead of only the current thread's, so the capture's
    /// own subscriber counts no matter which thread registers first.
    ///
    /// **Being counted is the whole contribution.** It is never installed as
    /// anyone's default and never receives an event. Verified by control: see
    /// `a_subscriberless_thread_must_not_disable_a_callsite_the_capture_needs`,
    /// which fails when this pin is removed and passes with it, whatever this
    /// subscriber answers.
    ///
    /// The two ways it could stop being invisible are not symmetric, and the
    /// difference is easy to get backwards:
    ///
    /// - **Interest is not a maximum.** `Interest::and` keeps the value when
    ///   two dispatchers agree and collapses to `sometimes()` when they differ.
    ///   This pin answers `never` (its `enabled` is false, and the default
    ///   `register_callsite` follows that), so pairing it with a capture that
    ///   answers `always` yields `sometimes` — a per-event `enabled()` call,
    ///   answered by whichever subscriber is actually in scope. That is why an
    ///   inert pin cannot silence a callsite someone else wants.
    /// - **The level hint *is* a maximum**, and a `None` hint is read as
    ///   `TRACE`. Hence the explicit `Some(OFF)` below.
    struct RegistryPin;

    impl tracing::Subscriber for RegistryPin {
        /// Explicit, and load-bearing — see
        /// `the_registry_pin_stays_invisible_to_the_global_max_level`.
        fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
            Some(tracing::level_filters::LevelFilter::OFF)
        }

        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            false
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, _: &tracing::Event<'_>) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// Holds the second dispatcher alive. Constructing a `Dispatch` is what
    /// registers it, so simply keeping this initialised is the mechanism.
    static REGISTRY_PIN: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();

    fn capture_warnings(run: impl FnOnce()) -> String {
        REGISTRY_PIN.get_or_init(|| tracing::Dispatch::new(RegistryPin));
        let _guard = WARNING_CAPTURE_LOCK.lock().unwrap();
        let logs = CapturedLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer(logs.clone())
            .without_time()
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        String::from_utf8(logs.0.lock().unwrap().clone()).unwrap()
    }

    /// Guards the `max_level_hint` override on [`RegistryPin`] against being
    /// removed as apparent dead code.
    ///
    /// The pin has to be *registered* to do its job, and every registered
    /// dispatcher feeds `tracing`'s global max level — which `rebuild_interest`
    /// computes as the maximum across live dispatchers, reading a `None` hint
    /// as `TRACE`. Dropping the override therefore raises this binary's global
    /// level from `OFF` to `TRACE` for good after the first capture. Measured
    /// both ways: with `Some(OFF)` the level follows exactly the `OFF -> WARN`
    /// path it follows with no pin at all; without the override it goes to
    /// `TRACE` and stays there.
    ///
    /// Nothing observable breaks when that happens, which is precisely why it
    /// wants a guard rather than a comment — every `trace!` and `debug!`
    /// callsite in the crate would quietly start being evaluated instead of
    /// short-circuiting.
    #[test]
    fn the_registry_pin_stays_invisible_to_the_global_max_level() {
        use tracing::Subscriber as _;

        assert_eq!(
            RegistryPin.max_level_hint(),
            Some(tracing::level_filters::LevelFilter::OFF),
            "a None hint is read as TRACE, which would raise the whole binary's \
             global max level as a side effect of pinning the dispatcher"
        );
    }

    /// A `warn!` callsite reachable from nowhere but the control test below.
    ///
    /// The defect being reproduced is in `tracing`'s **one-shot** callsite
    /// registration, so the callsite has to still be unregistered when the
    /// control runs. Any second caller would register it first and make the
    /// control vacuous.
    fn control_only_warn() {
        tracing::warn!("control-callsite-canary");
    }

    /// #558: a thread with no subscriber must not be able to disable a
    /// callsite that a concurrent capture depends on.
    ///
    /// The flake is `Interest::never()` cached **globally** for a callsite,
    /// resolved from whichever thread happens to register it first:
    ///
    /// - `tracing`'s event macro gates on the global max level *before*
    ///   consulting the callsite's interest. With no other subscriber in this
    ///   binary that level starts at `OFF`, so a subscriberless thread normally
    ///   short-circuits and never registers anything.
    /// - While a capture holds a live `Dispatch`, the level is `WARN`, and now
    ///   a subscriberless thread *does* reach the registration.
    /// - With a single live dispatcher, registration resolves interest from the
    ///   registering thread's own default — `NoSubscriber` — writing
    ///   `Interest::never()` into a process-global cache.
    ///
    /// The capturing thread then skips its `warn!` entirely and the capture
    /// comes back **empty**, which is the reported symptom. Under `--workspace`
    /// the foreign thread is real: the homonym `warn!` in this module is also
    /// driven by the `ai-memory-writer` thread and by other libtest threads,
    /// none of which hold a subscriber.
    ///
    /// Ordering, not luck, reproduces it: register from the foreign thread
    /// first, then ask the capture to observe the same callsite.
    #[test]
    fn a_subscriberless_thread_must_not_disable_a_callsite_the_capture_needs() {
        let logs = capture_warnings(|| {
            std::thread::spawn(control_only_warn)
                .join()
                .expect("control thread panicked");
            control_only_warn();
        });

        assert!(
            logs.contains("control-callsite-canary"),
            "a subscriberless thread registered this callsite as Interest::never() \
             and the capture went blind: {logs:?}"
        );
    }

    fn handoff_acceptance(
        handoff_id: HandoffId,
        workspace_id: WorkspaceId,
        project_id: ProjectId,
    ) -> HandoffAcceptance {
        HandoffAcceptance {
            handoff_id,
            workspace_id,
            project_id,
            accepting_agent: AgentKind::Codex,
            accepting_session: None,
            accepting_user: None,
            owner_filter: OwnerFilter::Any,
            receiving_cwd: None,
        }
    }

    /// Open a fresh DB with migrations applied + a default workspace
    /// and "scratch" project pre-created. Tuple-return keeps the
    /// tempdir alive for the duration of the test.
    // Issue #156 regression, class-wide: every AgentKind must survive
    // begin_session — i.e. the persisted sessions.agent_kind CHECK
    // constraint must enumerate every variant. Zero shipped with the enum
    // variant but without the CHECK migration (V26) and only a live test
    // caught the constraint failure; this pins the whole class so the next
    // agent addition fails here, before any deploy.
    #[test]
    fn begin_session_accepts_every_agent_kind() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        for kind in ai_memory_core::AgentKind::ALL {
            let session = NewSession {
                occurred_at: None,
                id: ai_memory_core::SessionId::new(),
                workspace_id: ws,
                project_id: proj,
                agent_kind: kind,
                cwd: None,
                actor_user: None,
                origin: None,
            };
            begin_session(&mut conn, &session).unwrap_or_else(|e| {
                panic!(
                    "sessions.agent_kind CHECK rejects '{}' — add it to the \
                     constraint with a new migration: {e}",
                    kind.as_str()
                )
            });
        }
    }

    /// The scheduler-state row commits in the same transaction as the
    /// project row: a failure creating it must leave no project behind, and
    /// a success must leave both. Before the fix the project committed first
    /// and the scheduler row was a separate statement, so a crash between
    /// them left a project with no scheduler state.
    #[test]
    fn scheduler_state_commits_with_the_project_creation() {
        let (_tmp, mut conn, ws, _proj) = fresh_db();
        // Make the scheduler-state insert fail once: the project creation
        // must roll back with it, not commit alone.
        conn.execute_batch(
            "CREATE TRIGGER fail_scheduler_state BEFORE INSERT ON auto_improve_scheduler_state \
             BEGIN SELECT RAISE(ABORT, 'forced scheduler state failure'); END;",
        )
        .unwrap();
        let err = get_or_create_project(&mut conn, &ws, "atomic-scope", None)
            .expect_err("the forced scheduler-state failure must abort project creation");
        assert!(
            err.to_string().contains("forced scheduler state failure"),
            "expected the scheduler-state failure, got: {err}"
        );
        let projects_after_failure: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM projects WHERE name = 'atomic-scope'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            projects_after_failure, 0,
            "project row must not survive a failed scheduler-state insert"
        );
        // The two other creation paths share the same transaction shape.
        let by_name = resolve_project_name_for_write(
            &mut conn,
            &ws,
            "atomic-by-name",
            None,
            false,
            false,
            crate::AccessMode::Open,
        );
        assert!(by_name.is_err(), "name-for-write creation must abort");
        let by_identity = resolve_project_by_identity(
            &mut conn,
            &ws,
            &acme_api_identity(),
            ai_memory_core::repository_identity::IdentityStyle::Path,
            false,
            "acme-api",
            None,
            None,
            None,
            crate::AccessMode::Open,
        );
        assert!(by_identity.is_err(), "identity creation must abort");
        let leftover: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM projects WHERE name IN ('atomic-by-name', 'acme-api')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(leftover, 0, "no creation path may commit the project alone");

        conn.execute_batch("DROP TRIGGER fail_scheduler_state;")
            .unwrap();
        let project_id = get_or_create_project(&mut conn, &ws, "atomic-scope", None).unwrap();
        let scheduler_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM auto_improve_scheduler_state \
                 WHERE workspace_id = ?1 AND project_id = ?2",
                params![ws.as_bytes(), project_id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            scheduler_rows, 1,
            "a successful creation must leave both rows committed"
        );
    }

    #[test]
    fn get_or_create_project_flags_homonym_across_workspaces() {
        let (_tmp, mut conn, _ws, _proj) = fresh_db();
        let ws_a = get_or_create_workspace(&mut conn, "alpha").unwrap();
        let ws_b = get_or_create_workspace(&mut conn, "beta").unwrap();
        let a_shared = get_or_create_project(&mut conn, &ws_a, "shared", None).unwrap();

        // "shared" already lives in `alpha`, so from `beta`'s side it is a
        // cross-workspace homonym; the owning workspace and unique names
        // flag nothing.
        {
            let tx = conn.transaction().unwrap();
            assert_eq!(
                project_name_in_other_workspaces(&tx, &ws_b, "shared").unwrap(),
                vec!["alpha".to_string()]
            );
            assert!(
                project_name_in_other_workspaces(&tx, &ws_a, "shared")
                    .unwrap()
                    .is_empty(),
                "the owning workspace must be excluded"
            );
            assert!(
                project_name_in_other_workspaces(&tx, &ws_b, "unique-name")
                    .unwrap()
                    .is_empty()
            );
        }

        // Creation is NOT blocked — the homonym is id-namespaced.
        let b_shared = get_or_create_project(&mut conn, &ws_b, "shared", None).unwrap();
        assert_ne!(
            a_shared, b_shared,
            "homonymous projects must get distinct ids"
        );
    }

    #[test]
    fn get_or_create_project_warns_when_creating_homonym_across_workspaces() {
        let (_tmp, mut conn, _ws, _proj) = fresh_db();
        let ws_a = get_or_create_workspace(&mut conn, "alpha").unwrap();
        let ws_b = get_or_create_workspace(&mut conn, "beta").unwrap();
        get_or_create_project(&mut conn, &ws_a, "shared", None).unwrap();

        let logs = capture_warnings(|| {
            get_or_create_project(&mut conn, &ws_b, "shared", None).unwrap();
        });
        assert!(
            logs.contains("already exists in other workspace")
                && logs.contains("shared")
                && logs.contains("alpha"),
            "homonym creation warning should name the project and other workspace: {logs}"
        );

        let logs = capture_warnings(|| {
            get_or_create_project(&mut conn, &ws_b, "shared", None).unwrap();
        });
        assert!(
            !logs.contains("already exists in other workspace"),
            "idempotent lookup must not warn: {logs}"
        );
    }

    #[test]
    fn ensure_project_with_id_warns_when_creating_homonym_across_workspaces() {
        let (_tmp, mut conn, _ws, _proj) = fresh_db();
        let ws_a = get_or_create_workspace(&mut conn, "alpha").unwrap();
        let ws_b = get_or_create_workspace(&mut conn, "beta").unwrap();
        get_or_create_project(&mut conn, &ws_a, "shared", None).unwrap();
        let id = ProjectId::new();

        let logs = capture_warnings(|| {
            ensure_project_with_id(&mut conn, id, ws_b, "shared", None, None).unwrap();
        });
        assert!(
            logs.contains("already exists in other workspace")
                && logs.contains("shared")
                && logs.contains("alpha"),
            "manifest project creation warning should name the project and other workspace: {logs}"
        );

        let logs = capture_warnings(|| {
            ensure_project_with_id(&mut conn, id, ws_b, "shared", None, None).unwrap();
        });
        assert!(
            !logs.contains("already exists in other workspace"),
            "idempotent manifest import must not warn: {logs}"
        );
    }

    #[test]
    fn ensure_project_with_id_does_not_warn_when_validation_fails() {
        let (_tmp, mut conn, _ws, _proj) = fresh_db();
        let ws_a = get_or_create_workspace(&mut conn, "alpha").unwrap();
        let ws_b = get_or_create_workspace(&mut conn, "beta").unwrap();
        get_or_create_project(&mut conn, &ws_a, "shared", None).unwrap();
        let id = ProjectId::new();
        ensure_project_with_id(&mut conn, id, ws_b, "other", None, None).unwrap();

        let logs = capture_warnings(|| {
            let err = ensure_project_with_id(&mut conn, id, ws_b, "shared", None, None)
                .expect_err("same id with different name must fail validation");
            assert!(
                matches!(err, StoreError::Duplicate(_)),
                "unexpected error: {err}"
            );
        });
        assert!(
            !logs.contains("already exists in other workspace"),
            "failed validation must not emit a creation warning: {logs}"
        );
    }

    #[test]
    fn delete_workspace_refuses_non_empty_then_cascades_with_force() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        upsert_page(&mut conn, &page(ws, proj, "notes/a.md", "body")).unwrap();
        let prepared = open_managed_run(&mut conn, &ws, &proj);

        // Non-empty (holds the "scratch" project + a page) → refused w/o force.
        let err = delete_workspace(&mut conn, &ws, false, Compaction::Skip, PurgeMode::Commit)
            .unwrap_err();
        assert!(
            matches!(err, StoreError::WorkspaceNotEmpty(n) if n >= 1),
            "expected WorkspaceNotEmpty, got {err:?}"
        );
        let ws_still: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM workspaces WHERE id = ?1",
                rusqlite::params![ws.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ws_still, 1, "refused delete must not touch the row");

        // Force cascades: project + page gone, workspace row gone.
        let summary =
            delete_workspace(&mut conn, &ws, true, Compaction::Skip, PurgeMode::Commit).unwrap();
        assert!(
            summary.projects_deleted >= 1 && summary.pages_deleted >= 1,
            "{summary:?}"
        );
        assert_eq!(summary.workstreams_deleted, 1);
        assert_eq!(summary.managed_runs_deleted, 1);
        assert_eq!(
            summary.workstream_ids,
            vec![prepared.workstream_id.to_string()]
        );
        let proj_left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM projects WHERE workspace_id = ?1",
                rusqlite::params![ws.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(proj_left, 0, "projects must cascade on workspace delete");

        // Deleting again → NotFound.
        assert!(matches!(
            delete_workspace(&mut conn, &ws, true, Compaction::Skip, PurgeMode::Commit)
                .unwrap_err(),
            StoreError::NotFound(_)
        ));
    }

    #[test]
    fn delete_workspace_empty_succeeds_without_force() {
        let (_tmp, mut conn, _ws, _proj) = fresh_db();
        let empty = get_or_create_workspace(&mut conn, "orphan-ws").unwrap();
        let summary = delete_workspace(
            &mut conn,
            &empty,
            false,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        assert_eq!(summary.projects_deleted, 0);
        assert_eq!(summary.pages_deleted, 0);
        assert_eq!(summary.workstreams_deleted, 0);
        assert_eq!(summary.managed_runs_deleted, 0);
        assert!(summary.workstream_ids.is_empty());
    }

    #[test]
    fn rename_workspace_updates_name_and_rejects_collision() {
        let (_tmp, mut conn, _default_ws, _proj) = fresh_db();
        let ws = get_or_create_workspace(&mut conn, "team").unwrap();
        get_or_create_workspace(&mut conn, "taken").unwrap();

        rename_workspace(&mut conn, &ws, "renamed").unwrap();
        let name: String = conn
            .query_row(
                "SELECT name FROM workspaces WHERE id = ?1",
                rusqlite::params![ws.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(name, "renamed", "name column updated in place");

        assert!(matches!(
            rename_workspace(&mut conn, &ws, "taken").unwrap_err(),
            StoreError::WorkspaceNameTaken(_)
        ));
        assert!(matches!(
            rename_workspace(&mut conn, &ws, "   ").unwrap_err(),
            StoreError::InvalidWorkspaceName(_)
        ));
    }

    /// Hook capture, the global preferences scope and the profiles find the
    /// default workspace by name, so renaming it would strand them (#2811).
    #[test]
    fn rename_workspace_refuses_the_default_workspace() {
        let (_tmp, mut conn, default_ws, _scratch) = fresh_db();
        let team = get_or_create_workspace(&mut conn, "team").unwrap();

        let refused = rename_workspace(&mut conn, &default_ws, "home");
        assert!(matches!(refused, Err(StoreError::InvalidWorkspaceName(_))));
        let name: String = conn
            .query_row(
                "SELECT name FROM workspaces WHERE id = ?1",
                rusqlite::params![default_ws.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(name, "default", "a refused rename leaves the name alone");

        // Control: any other workspace still renames.
        rename_workspace(&mut conn, &team, "crew").unwrap();
    }

    #[test]
    fn rename_workspace_reresolves_links_naming_either_name() {
        let (_tmp, mut conn, default_ws, scratch) = fresh_db();
        let team = get_or_create_workspace(&mut conn, "team").unwrap();
        let api = get_or_create_project(&mut conn, &team, "api", None).unwrap();
        let other = get_or_create_workspace(&mut conn, "other").unwrap();
        let other_api = get_or_create_project(&mut conn, &other, "api", None).unwrap();
        let target_path = "notes/target.md";
        let target = page(team, api, target_path, "target");
        let target_id = upsert_page(&mut conn, &target).unwrap();
        let other_page = page(other, other_api, target_path, "other");
        let other_id = upsert_page(&mut conn, &other_page).unwrap();

        let link = |ws: &str| LinkTarget {
            workspace: Some(ws.into()),
            project: Some("api".into()),
            path: PagePath::new(target_path).unwrap(),
            relation: None,
        };
        // An observer in a third workspace names the renamed workspace by its
        // old and its new name, and names an unrelated workspace as a control.
        let mut observer = page(default_ws, scratch, "notes/observer.md", "observer");
        observer.links = vec![link("team"), link("crew"), link("other")];
        let observer_id = upsert_page(&mut conn, &observer).unwrap();
        // A project-only edge inside the renamed workspace resolves through
        // the page's workspace id, which the rename leaves alone.
        let mut local = page(team, api, "notes/local.md", "local");
        local.links.push(LinkTarget {
            workspace: None,
            project: Some("api".into()),
            path: PagePath::new(target_path).unwrap(),
            relation: None,
        });
        let local_id = upsert_page(&mut conn, &local).unwrap();

        let edge = |conn: &Connection, from: PageId, ws: Option<&str>| {
            conn.query_row(
                "SELECT to_page_id FROM links WHERE from_page_id = ?1 AND to_workspace IS ?2",
                params![from.as_bytes(), ws],
                |r| r.get::<_, Option<Vec<u8>>>(0),
            )
            .unwrap()
            .map(|b| PageId::from_slice(&b).unwrap())
        };
        assert_eq!(edge(&conn, observer_id, Some("team")), Some(target_id));
        assert_eq!(edge(&conn, observer_id, Some("crew")), None);
        assert_eq!(edge(&conn, observer_id, Some("other")), Some(other_id));
        assert_eq!(edge(&conn, local_id, None), Some(target_id));

        rename_workspace(&mut conn, &team, "crew").unwrap();

        assert_eq!(
            edge(&conn, observer_id, Some("team")),
            None,
            "old-name link must go unresolved"
        );
        assert_eq!(
            edge(&conn, observer_id, Some("crew")),
            Some(target_id),
            "new-name link must resolve to the renamed workspace's page"
        );
        assert_eq!(edge(&conn, observer_id, Some("other")), Some(other_id));
        assert_eq!(edge(&conn, local_id, None), Some(target_id));
    }

    /// Before #1042 a `[[_global:path]]` row stored no workspace, and the
    /// reserved project resolves in the workspace named `default`, which can no
    /// longer be renamed (#2811). An install that renamed it before can still
    /// rename it back.
    #[test]
    fn rename_workspace_reresolves_legacy_global_links() {
        let (_tmp, mut conn, default_ws, _scratch) = fresh_db();
        let global = get_or_create_project(
            &mut conn,
            &default_ws,
            ai_memory_core::GLOBAL_SCOPE_PROJECT,
            None,
        )
        .unwrap();
        let other = get_or_create_workspace(&mut conn, "other").unwrap();
        let observer = get_or_create_project(&mut conn, &other, "observer", None).unwrap();
        let target_path = "notes/target.md";
        let target = page(default_ws, global, target_path, "target");
        let target_id = upsert_page(&mut conn, &target).unwrap();
        let mut source = page(other, observer, "notes/source.md", "source");
        source.links.push(LinkTarget {
            workspace: None,
            project: Some(ai_memory_core::GLOBAL_SCOPE_PROJECT.into()),
            path: PagePath::new(target_path).unwrap(),
            relation: None,
        });
        let source_id = upsert_page(&mut conn, &source).unwrap();
        conn.execute(
            "UPDATE links SET to_workspace = NULL WHERE from_page_id = ?1",
            params![source_id.as_bytes()],
        )
        .unwrap();
        let edge = |conn: &Connection| {
            conn.query_row(
                "SELECT to_page_id FROM links WHERE from_page_id = ?1",
                params![source_id.as_bytes()],
                |r| r.get::<_, Option<Vec<u8>>>(0),
            )
            .unwrap()
            .map(|b| PageId::from_slice(&b).unwrap())
        };
        assert_eq!(edge(&conn), Some(target_id));

        // What a rename of `default` by an earlier release left behind: the
        // workspace under another name and the legacy edge unresolved.
        conn.execute(
            "UPDATE workspaces SET name = 'home' WHERE id = ?1",
            params![default_ws.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "UPDATE links SET to_page_id = NULL WHERE from_page_id = ?1",
            params![source_id.as_bytes()],
        )
        .unwrap();
        assert_eq!(edge(&conn), None);

        rename_workspace(&mut conn, &default_ws, "default").unwrap();
        assert_eq!(
            edge(&conn),
            Some(target_id),
            "a legacy _global link must resolve again once default is back"
        );
    }

    #[test]
    fn token_retention_preserves_scope_boundary_tools_and_totals() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let other_ws = get_or_create_workspace(&mut conn, "other-ws").unwrap();
        let other_ws_proj = get_or_create_project(&mut conn, &other_ws, "default", None).unwrap();
        let closed = SessionId::new();
        let open = SessionId::new();
        let foreign = SessionId::new();
        let foreign_ws = SessionId::new();
        for (sid, workspace, project, ended) in [
            (closed, ws, proj, true),
            (open, ws, proj, false),
            (foreign, ws, other, true),
            (foreign_ws, other_ws, other_ws_proj, true),
        ] {
            begin_session(&mut conn, &hook_session(sid, workspace, project, None)).unwrap();
            if ended {
                conn.execute(
                    "UPDATE sessions SET ended_at=1 WHERE id=?1",
                    params![sid.as_bytes()],
                )
                .unwrap();
            }
            for (id, at) in [("old", 99_i64), ("boundary", 100)] {
                conn.execute("INSERT INTO token_calls(session_id,call_id,input_tokens,output_tokens,cache_write_tokens,cache_read_tokens,observed_at) VALUES(?1,?2,10,2,0,0,?3)", params![sid.as_bytes(),id,at]).unwrap();
                conn.execute("INSERT INTO token_call_tools(session_id,call_id,tool_id,tool_name,relation) VALUES(?1,?2,'t','test','requested')", params![sid.as_bytes(),id]).unwrap();
            }
        }
        conn.execute("INSERT INTO session_usage(session_id,input_tokens,output_tokens,cache_write_tokens,cache_read_tokens,updated_at) VALUES(?1,25,4,0,0,1)", params![closed.as_bytes()]).unwrap();
        assert_eq!(
            prune_token_call_tools(&mut conn, ws, proj, 100, 1).unwrap(),
            1
        );
        assert_eq!(
            prune_token_call_tools(&mut conn, ws, proj, 100, 1).unwrap(),
            0
        );
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(count("SELECT COUNT(*) FROM token_calls"), 8);
        assert_eq!(count("SELECT COUNT(*) FROM token_call_tools"), 7);
        assert_eq!(count("SELECT input_tokens FROM session_usage"), 25);
        for sid in [open, foreign, foreign_ws] {
            let n: i64 = conn
                .query_row(
                    "SELECT count(*) FROM token_call_tools WHERE session_id=?1 AND call_id='old'",
                    params![sid.as_bytes()],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1);
        }
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM token_call_tools WHERE session_id=?1 AND call_id='boundary'",
                params![closed.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn token_tool_prune_then_resume_preserves_call_identity_and_totals() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        begin_session(&mut conn, &hook_session(sid, ws, proj, None)).unwrap();
        let call = |id: &str, input| ai_memory_core::TokenCall {
            context: None,
            call_id: id.into(),
            input_tokens: input,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            model: None,
        };
        let old = call("old", 20);
        upsert_token_calls(&mut conn, sid, std::slice::from_ref(&old)).unwrap();
        conn.execute(
            "UPDATE token_calls SET observed_at=1 WHERE session_id=?1",
            params![sid.as_bytes()],
        )
        .unwrap();
        conn.execute("INSERT INTO token_call_tools(session_id,call_id,tool_id,tool_name,relation) VALUES(?1,'old','t','test','requested')", params![sid.as_bytes()]).unwrap();
        conn.execute(
            "UPDATE sessions SET ended_at=1 WHERE id=?1",
            params![sid.as_bytes()],
        )
        .unwrap();
        assert_eq!(
            prune_token_call_tools(&mut conn, ws, proj, 2, 1).unwrap(),
            1
        );
        let n: i64 = conn
            .query_row(
                "SELECT input_tokens FROM session_usage WHERE session_id=?1",
                params![sid.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 20);
        let old_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM token_calls WHERE session_id=?1 AND call_id='old'",
                params![sid.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            old_count, 1,
            "prune must preserve the original call before replay"
        );
        conn.execute(
            "UPDATE sessions SET ended_at=NULL WHERE id=?1",
            params![sid.as_bytes()],
        )
        .unwrap();
        upsert_token_calls(&mut conn, sid, &[old, call("new", 10)]).unwrap();
        let result: (i64, i64) = conn.query_row("SELECT input_tokens,(SELECT COUNT(*) FROM token_calls WHERE session_id=?1) FROM session_usage WHERE session_id=?1", params![sid.as_bytes()], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(result, (30, 2));
    }

    #[test]
    fn token_batch_reuses_inserts_and_rebinds_optional_context() {
        use ai_memory_core::{TokenCall, TokenCallContext, TokenToolRef, TokenToolRelation};
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        begin_session(&mut conn, &hook_session(sid, ws, proj, None)).unwrap();
        // SQLite authorizes an INSERT when it compiles the statement.
        // Count prepares rather than timing the writer on a busy CI host.
        let prepares = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&prepares);
        conn.authorizer(Some(move |context: AuthContext<'_>| {
            if let AuthAction::Insert {
                table_name: "token_calls" | "token_call_tools",
            } = context.action
            {
                counter.fetch_add(1, Ordering::Relaxed);
            }
            Authorization::Allow
        }))
        .unwrap();
        let call = |id: &str, context| TokenCall {
            call_id: id.into(),
            model: None,
            input_tokens: 10,
            output_tokens: 1,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            context,
        };
        let tool = |id: &str, is_error| TokenToolRef {
            id: id.into(),
            name: "test".into(),
            relation: TokenToolRelation::Requested,
            is_error,
        };
        let context = TokenCallContext {
            turn_id: Some("turn".into()),
            tools: vec![tool("x", Some(true)), tool("y", None)],
            ..Default::default()
        };
        upsert_token_calls(&mut conn, sid, &[call("a", Some(context)), call("b", None)]).unwrap();
        assert_eq!(prepares.load(Ordering::Relaxed), 2);
        let matched: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM token_calls c
                 LEFT JOIN token_call_tools t USING(session_id, call_id)
                 WHERE c.session_id = ?1 AND (
                    (c.call_id = 'a' AND c.turn_id = 'turn' AND t.tool_id = 'x' AND t.is_error = 1)
                 OR (c.call_id = 'a' AND c.turn_id = 'turn' AND t.tool_id = 'y' AND t.is_error IS NULL)
                 OR (c.call_id = 'b' AND c.turn_id IS NULL AND t.tool_id IS NULL))",
                [sid.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(matched, 3);
    }

    #[test]
    fn token_calls_are_atomic_idempotent_and_follow_session_deletion() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        begin_session(&mut conn, &hook_session(sid, ws, proj, None)).unwrap();
        let mut call = ai_memory_core::TokenCall {
            context: None,
            call_id: "response-1".into(),
            input_tokens: 100,
            output_tokens: 10,
            cache_read_tokens: 20,
            cache_write_tokens: 0,
            model: Some("test-model".into()),
        };
        upsert_token_calls(&mut conn, sid, &[call.clone(), call.clone()]).unwrap();
        call.output_tokens = 30;
        upsert_token_calls(&mut conn, sid, &[call.clone()]).unwrap();
        call.output_tokens = 5;
        upsert_token_calls(&mut conn, sid, &[call.clone()]).unwrap();
        let totals:(u64,u64,u64)=conn.query_row("SELECT input_tokens,output_tokens,(SELECT COUNT(*) FROM token_calls) FROM session_usage WHERE session_id=?1",params![sid.as_bytes()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(totals, (100, 30, 1));
        assert!(upsert_token_calls(&mut conn, SessionId::new(), &[call]).is_err());
        let rows: u64 = conn
            .query_row("SELECT COUNT(*) FROM token_calls", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        let rows: u64 = conn
            .query_row("SELECT COUNT(*) FROM token_calls", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }

    fn fresh_db() -> (
        TempDir,
        Connection,
        ai_memory_core::WorkspaceId,
        ai_memory_core::ProjectId,
    ) {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.sqlite");
        let mut conn = Connection::open(&db_path).unwrap();
        // A fixture needs no durability. SQLite's defaults (rollback journal,
        // synchronous=FULL) fsync every transaction, and nextest runs ~120 of
        // these in parallel, so the suite was disk-bound: 0.3s per test alone,
        // 2s+ under load. Production sets WAL + NORMAL in `Store::open`; these
        // tests exercise SQL, not the journal.
        conn.pragma_update(None, "journal_mode", "MEMORY").unwrap();
        conn.pragma_update(None, "synchronous", "OFF").unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::migrations::run(&mut conn).unwrap();
        let ws = get_or_create_workspace(&mut conn, "default").unwrap();
        let proj = get_or_create_project(&mut conn, &ws, "scratch", None).unwrap();
        (tmp, conn, ws, proj)
    }

    fn hook_session(
        id: SessionId,
        ws: WorkspaceId,
        proj: ProjectId,
        owner: Option<&str>,
    ) -> NewSession {
        NewSession {
            occurred_at: None,
            id,
            workspace_id: ws,
            project_id: proj,
            agent_kind: AgentKind::Codex,
            cwd: None,
            actor_user: owner.map(str::to_owned),
            origin: None,
        }
    }

    fn hook_observation(session: &NewSession) -> NewObservation {
        NewObservation {
            occurred_at: None,
            session_id: session.id,
            workspace_id: session.workspace_id,
            project_id: session.project_id,
            kind: ObservationKind::UserPrompt,
            extension: None,
            source_event: None,
            title: "hook".into(),
            body: "observation".into(),
            importance: 5,
            file_path: None,
            trust_class: None,
        }
    }

    /// Seed a session with one observation and a derived page, return the ids.
    fn seed_session(
        conn: &mut Connection,
        ws: WorkspaceId,
        proj: ProjectId,
        marker: &str,
    ) -> (SessionId, PageId) {
        let sid = SessionId::new();
        let session = hook_session(sid, ws, proj, None);
        begin_session(conn, &session).unwrap();
        let mut obs = hook_observation(&session);
        obs.body = format!("obs-{marker}");
        insert_observation(conn, &obs).unwrap();
        let page_id = upsert_page(
            conn,
            &page(
                ws,
                proj,
                &format!("sessions/{marker}.md"),
                &format!("page-{marker}"),
            ),
        )
        .unwrap();
        end_session(conn, &sid, Some(&page_id)).unwrap();
        (sid, page_id)
    }

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Insert one managed workstream event carrying a distinctive marker.
    /// `workstream_events` cascades out of `workstreams`, which cascades out
    /// of `projects` — so a project purge removes these rows without ever
    /// running a `DELETE` statement against the table itself.
    fn seed_workstream_event(
        conn: &Connection,
        workstream_id: &ai_memory_core::WorkstreamId,
        marker: &str,
    ) {
        conn.execute(
            "INSERT INTO workstream_events (workstream_id, sequence, event_id, agent_kind, \
             native_session_id, kind, role, content, created_at) \
             VALUES (?1, 1, ?2, 'claude-code', 'native-1', 'message', 'user', ?3, ?4)",
            rusqlite::params![
                workstream_id.as_bytes(),
                format!("evt-{marker}"),
                format!("evt-body-{marker}"),
                Timestamp::now().as_microsecond(),
            ],
        )
        .unwrap();
    }

    /// Round-trip: recorded chunks come back ordered by index, and `clear`
    /// empties them. A different fingerprint's rows are untouched (#621).
    #[test]
    fn bootstrap_chunk_progress_round_trips_and_clears() {
        let (_tmp, conn, _ws, _proj) = fresh_db();

        record_bootstrap_chunk(&conn, "fp-a", 1, r#"{"pages":[]}"#, "second chunk").unwrap();
        record_bootstrap_chunk(&conn, "fp-a", 0, r#"{"pages":[]}"#, "first chunk").unwrap();
        record_bootstrap_chunk(&conn, "fp-b", 0, r#"{"pages":[]}"#, "other run").unwrap();

        let loaded = load_bootstrap_progress(&conn, "fp-a").unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].chunk_index, 0);
        assert_eq!(loaded[0].rationale, "first chunk");
        assert_eq!(loaded[1].chunk_index, 1);
        assert_eq!(loaded[1].rationale, "second chunk");

        // Re-recording the same (fingerprint, chunk_index) replaces the row
        // rather than duplicating it — `INSERT OR REPLACE` idempotency.
        record_bootstrap_chunk(&conn, "fp-a", 0, r#"{"pages":[]}"#, "first chunk v2").unwrap();
        let loaded = load_bootstrap_progress(&conn, "fp-a").unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].rationale, "first chunk v2");

        clear_bootstrap_progress(&conn, "fp-a").unwrap();
        assert!(load_bootstrap_progress(&conn, "fp-a").unwrap().is_empty());
        assert_eq!(
            load_bootstrap_progress(&conn, "fp-b").unwrap().len(),
            1,
            "clearing one fingerprint must not touch another"
        );
    }

    /// The default for a project purge is the same logical delete `#387`
    /// documented for a session purge. Pinned so the CLI help, the admin route
    /// docs and `docs/lifecycle-ops.md` cannot drift away from the behaviour:
    /// if this starts failing, byte-level removal became the default and all
    /// three need updating together.
    #[test]
    fn purge_project_tombstones_the_scope_against_resurrection() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        seed_session(&mut conn, ws, proj, "canaryproj");

        assert!(
            !scope_is_purged(&conn, &ws, &proj).unwrap(),
            "a live project is not tombstoned"
        );

        purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            false,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();

        assert!(
            scope_is_purged(&conn, &ws, &proj).unwrap(),
            "purge must tombstone the scope so reindex cannot resurrect it"
        );
        // A different, un-purged project in the same workspace is unaffected.
        assert!(
            !scope_is_purged(&conn, &ws, &ai_memory_core::ProjectId::new()).unwrap(),
            "the tombstone is scoped to the purged project id only"
        );
    }

    #[test]
    fn delete_workspace_tombstones_the_whole_workspace() {
        let (_tmp, mut conn, ws, proj) = fresh_db();

        delete_workspace(&mut conn, &ws, true, Compaction::Skip, PurgeMode::Commit).unwrap();

        // The whole-workspace tombstone covers every project id in that ws,
        // including ones whose rows are already gone via cascade.
        assert!(scope_is_purged(&conn, &ws, &proj).unwrap());
        assert!(scope_is_purged(&conn, &ws, &ai_memory_core::ProjectId::new()).unwrap());
        // A different workspace is not affected by the sentinel.
        assert!(!scope_is_purged(&conn, &ai_memory_core::WorkspaceId::new(), &proj).unwrap());
    }

    #[test]
    fn purge_project_is_a_logical_delete_by_default() {
        let (tmp, mut conn, ws, proj) = fresh_db();
        let db_path = tmp.path().join("test.sqlite");
        seed_session(&mut conn, ws, proj, "canaryproj");

        let summary = purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            false,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        assert!(!summary.compacted, "the default does not VACUUM");

        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
        let bytes = std::fs::read(&db_path).unwrap();
        assert!(
            bytes.windows(14).any(|w| w == b"obs-canaryproj"),
            "documented boundary: purge-project is a logical delete. If this now \
             fails, byte-level removal became the default and the #540 note, the \
             CLI help and docs/lifecycle-ops.md all need updating to match."
        );
    }

    /// The opt-in half. Paired with `purge_project_is_a_logical_delete_by_default`
    /// so the two together pin the difference between what the command promises
    /// and what it offers.
    #[test]
    fn purge_project_with_reclaim_removes_the_bytes_from_the_file() {
        let (tmp, mut conn, ws, proj) = fresh_db();
        let db_path = tmp.path().join("test.sqlite");
        seed_session(&mut conn, ws, proj, "canaryproj");
        // A second project in the same workspace must survive untouched.
        let other = get_or_create_project(&mut conn, &ws, "keeper", None).unwrap();
        seed_session(&mut conn, ws, other, "survivor");

        let summary = purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            false,
            Compaction::Reclaim,
            PurgeMode::Commit,
        )
        .unwrap();
        assert!(summary.compacted, "the summary reports that VACUUM ran");

        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
        let bytes = std::fs::read(&db_path).unwrap();
        assert!(
            !bytes.windows(14).any(|w| w == b"obs-canaryproj"),
            "Reclaim must remove the purged project's text from the database file"
        );
        assert!(
            bytes.windows(12).any(|w| w == b"obs-survivor"),
            "the sibling project's text is untouched by the compaction"
        );
    }

    /// A preview's counts come from the same `SELECT`s the confirmed path
    /// uses to decide what to delete, not a separately-maintained estimate,
    /// so a preview and the confirmed run right after it must agree exactly
    /// (barring a write landing in between, which neither this nor a real
    /// `--confirm`-less-then-`--confirm` operator workflow can rule out).
    #[test]
    fn purge_project_dry_run_reports_the_same_counts_a_real_purge_would() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        seed_session(&mut conn, ws, proj, "canaryproj");

        let preview = purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            false,
            Compaction::Skip,
            PurgeMode::Preview,
        )
        .expect("a dry run must not error");
        assert_eq!(preview.pages_deleted, 1);
        assert_eq!(preview.sessions_deleted, 1);
        assert_eq!(preview.observations_deleted, 1);
        assert!(!preview.compacted, "a rolled-back run never reclaims bytes");

        let real = purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            false,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect("the confirmed purge must still succeed after the preview");
        assert_eq!(
            (
                real.pages_deleted,
                real.sessions_deleted,
                real.observations_deleted
            ),
            (
                preview.pages_deleted,
                preview.sessions_deleted,
                preview.observations_deleted
            ),
            "the dry run's counts must match what the confirmed run actually deletes"
        );
    }

    /// The incident this feature guards against: an operator purged a
    /// project believing it held 0 sessions / 0 pages, and it actually held
    /// over a thousand observations whose `project_id` pointed at the purged
    /// project even though their `session_id` belonged to a session that
    /// lived in a *different* project (a pre-#871 Windows path-casing
    /// split). `purge_project` counts `observations` directly by
    /// `project_id`, not by joining through `sessions`, so this must still
    /// show up in a dry run's `observations_deleted` — the exact number a
    /// naive "count sessions, look empty" check would miss.
    #[test]
    fn purge_project_dry_run_counts_observations_whose_session_lives_in_another_project() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other = get_or_create_project(&mut conn, &ws, "elsewhere", None).unwrap();

        // The session (and its own observation) live in `other`, not `proj`.
        let (sid, _page) = seed_session(&mut conn, ws, other, "elsewhere-owner");

        // A second observation of that same session is stamped into `proj` —
        // the split this test pins.
        let stray = NewObservation {
            session_id: sid,
            workspace_id: ws,
            project_id: proj,
            kind: ObservationKind::UserPrompt,
            extension: None,
            source_event: None,
            title: "stray".into(),
            body: "obs-stray-in-doomed-project".into(),
            importance: 5,

            occurred_at: None,
            file_path: None,
            trust_class: None,
        };
        insert_observation(&mut conn, &stray).unwrap();

        let preview = purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            false,
            Compaction::Skip,
            PurgeMode::Preview,
        )
        .expect("a dry run must not error");
        assert_eq!(
            preview.sessions_deleted, 0,
            "the session row itself lives in `other`, not the previewed project"
        );
        assert_eq!(
            preview.observations_deleted, 1,
            "the stray observation stamped into the previewed project must still be counted"
        );

        // Nothing was actually touched: the session and its own observation
        // in `other` are both still there, dry run or not.
        let survived: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE id = ?1",
                rusqlite::params![&sid.as_bytes()[..]],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            survived, 1,
            "the session in the other project must survive the dry run"
        );
    }

    /// Bite check: every project-scoped row count, the purge tombstone, and
    /// the audit trail must all be identical before and after a
    /// [`PurgeMode::Preview`] run. If `Preview` ever fell through to the
    /// `Commit` path's `DELETE` / tombstone insert / audit insert, this is
    /// the test that would catch it.
    #[test]
    fn purge_project_dry_run_changes_nothing() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let prepared = open_managed_run(&mut conn, &ws, &proj);
        seed_workstream_event(&conn, &prepared.workstream_id, "canaryevt");
        seed_session(&mut conn, ws, proj, "canaryproj");

        let before = row_snapshot(&conn);

        let preview = purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            true, // force: a live managed run sits under this project
            Compaction::Skip,
            PurgeMode::Preview,
        )
        .expect("a dry run must not error even with a live managed run");
        assert!(preview.pages_deleted >= 1);
        assert!(preview.observations_deleted >= 1);
        assert_eq!(preview.workstreams_deleted, 1);
        assert_eq!(preview.managed_runs_deleted, 1);

        let after = row_snapshot(&conn);
        assert_eq!(
            before, after,
            "a dry run must leave every project-scoped table's row count unchanged"
        );
    }

    /// The mirror of the incident this whole feature guards against: instead
    /// of the purged project holding more than it looks like (rows counted
    /// in `observations_deleted`), purging it reaches OUT and takes rows
    /// from a project the operator never named. `observations.session_id`
    /// is `ON DELETE CASCADE` (V01) with no regard for the observation's own
    /// `project_id`, and `handoffs.from_session_id` /
    /// `accepted_by_session` are `ON DELETE SET NULL` (V02) — neither of
    /// which the plain `observations_deleted`/`handoffs_deleted` counts (by
    /// `project_id = P`) can see, because these rows belong to a different
    /// project.
    #[test]
    fn purge_project_counts_collateral_damage_in_another_project() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other = get_or_create_project(&mut conn, &ws, "other-project", None).unwrap();

        // A session (and its own observation) rooted in the project being
        // purged.
        let (sid, _page) = seed_session(&mut conn, ws, proj, "owner");

        // An observation in the OTHER project, stamped by the same session.
        let stray_observation = NewObservation {
            session_id: sid,
            workspace_id: ws,
            project_id: other,
            kind: ObservationKind::UserPrompt,
            extension: None,
            source_event: None,
            title: "stray".into(),
            body: "obs-in-other-project".into(),
            importance: 5,

            occurred_at: None,
            file_path: None,
            trust_class: None,
        };
        insert_observation(&mut conn, &stray_observation).unwrap();

        // A handoff in the OTHER project, authored by that same session.
        insert_handoff(
            &mut conn,
            &NewHandoff {
                workspace_id: ws,
                project_id: other,
                from_session_id: Some(sid),
                from_agent: ai_memory_core::AgentKind::ClaudeCode,
                to_agent: None,
                cwd: None,
                summary: "handoff in other project".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();

        let preview = purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            false,
            Compaction::Skip,
            PurgeMode::Preview,
        )
        .expect("a preview must not error");
        assert_eq!(
            preview.collateral_observations_deleted, 1,
            "the observation in the other project must be counted as collateral"
        );
        assert_eq!(
            preview.collateral_handoffs_denulled, 1,
            "the handoff in the other project must be counted as collateral"
        );
        // The preview changed nothing: both rows are still exactly as seeded.
        let obs_in_other: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM observations WHERE project_id = ?1",
                rusqlite::params![&other.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(obs_in_other, 1);

        let real = purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            false,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect("the confirmed purge must succeed");
        assert_eq!(real.collateral_observations_deleted, 1);
        assert_eq!(real.collateral_handoffs_denulled, 1);

        // The prediction must match what the cascade actually did: the
        // collateral observation is really gone from the other project (its
        // own project row was never touched)...
        let obs_in_other_after: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM observations WHERE project_id = ?1",
                rusqlite::params![&other.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            obs_in_other_after, 0,
            "the collaterally-cascaded observation must actually be gone"
        );
        // ...and the handoff row itself survives (it belongs to `other`,
        // which was never purged) but its session reference is nulled, not
        // the row.
        let (handoffs_in_other, from_session_id): (i64, Option<Vec<u8>>) = conn
            .query_row(
                "SELECT COUNT(*), MAX(from_session_id) FROM handoffs WHERE project_id = ?1",
                rusqlite::params![&other.as_bytes()[..]],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            handoffs_in_other, 1,
            "the handoff row in the other project must survive"
        );
        assert!(
            from_session_id.is_none(),
            "the handoff's from_session_id must be nulled, not the row deleted"
        );
    }

    /// Row counts of every table a real purge touches, used to prove a dry
    /// run changed nothing. `purged_scopes` and `audit_log` are included
    /// deliberately: both are written inside the same transaction as the
    /// delete, so a rollback must take them back out too, not just the
    /// cascade.
    fn row_snapshot(conn: &Connection) -> Vec<(&'static str, i64)> {
        [
            "pages",
            "sessions",
            "observations",
            "handoffs",
            "page_embeddings",
            "workstreams",
            "managed_runs",
            "workstream_events",
            "projects",
            "workspaces",
            "purged_scopes",
            "audit_log",
        ]
        .iter()
        .map(|table| {
            (
                *table,
                count(conn, &format!("SELECT COUNT(*) FROM {table}")),
            )
        })
        .collect()
    }

    /// The reason `reclaim_freed_pages` rebuilds all three FTS indexes rather
    /// than the two a session purge needs.
    ///
    /// `workstream_events` is an external-content FTS5 table whose rows leave
    /// via the `projects` → `workstreams` → `workstream_events` cascade. A
    /// cascade does not fire the `AFTER DELETE` trigger that would remove the
    /// row from the index (`recursive_triggers` is off), so both the index
    /// entry and its tokens survive the delete. Rebuilding only `pages_fts`
    /// and `observations_fts` — the set a session purge needs — would leave a
    /// managed agent's transcript text in the file after an operator asked for
    /// it to be reclaimed.
    #[test]
    fn reclaim_clears_workstream_event_text_that_left_via_cascade() {
        let (tmp, mut conn, ws, proj) = fresh_db();
        let db_path = tmp.path().join("test.sqlite");
        let prepared = open_managed_run(&mut conn, &ws, &proj);
        seed_workstream_event(&conn, &prepared.workstream_id, "canaryevt");

        // Present before the purge, both in the file and in the index.
        let indexed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM workstream_events_fts \
                 WHERE workstream_events_fts MATCH '\"canaryevt\"'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(indexed, 1, "the event is searchable before the purge");

        purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            true,
            Compaction::Reclaim,
            PurgeMode::Commit,
        )
        .unwrap();

        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
        let bytes = std::fs::read(&db_path).unwrap();
        // Assert on the *token*, not the whole hyphenated body. The body only
        // ever existed contiguously in the content table, which `VACUUM` clears
        // on its own; what survives an ordinary delete is the tokenized form
        // inside the FTS5 segments, and only a `rebuild` removes that. Asserting
        // on the full string would pass with or without the rebuild and prove
        // nothing.
        assert!(
            !bytes.windows(9).any(|w| w == b"canaryevt"),
            "Reclaim must clear workstream event tokens; if this fails, the \
             workstream_events_fts rebuild was dropped from reclaim_freed_pages \
             and a managed transcript's text survives a compacted purge"
        );
    }

    /// `delete_workspace` takes the same path and makes the same promise.
    #[test]
    fn delete_workspace_reclaim_removes_the_bytes_and_reports_it() {
        let (tmp, mut conn, ws, proj) = fresh_db();
        let db_path = tmp.path().join("test.sqlite");
        seed_session(&mut conn, ws, proj, "canaryws");

        let skipped = {
            let other = get_or_create_workspace(&mut conn, "doomed").unwrap();
            delete_workspace(
                &mut conn,
                &other,
                false,
                Compaction::Skip,
                PurgeMode::Commit,
            )
            .unwrap()
        };
        assert!(!skipped.compacted, "the default does not VACUUM");

        let summary =
            delete_workspace(&mut conn, &ws, true, Compaction::Reclaim, PurgeMode::Commit).unwrap();
        assert!(summary.compacted, "the summary reports that VACUUM ran");

        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
        let bytes = std::fs::read(&db_path).unwrap();
        assert!(
            !bytes.windows(12).any(|w| w == b"obs-canaryws"),
            "Reclaim must remove the deleted workspace's text from the file"
        );
    }

    /// A preview's counts come from the same `SELECT`s the confirmed path
    /// uses to decide what to delete, not a separately-maintained estimate,
    /// so a preview and the confirmed run right after it must agree exactly —
    /// compared as the whole struct, not a hand-picked subset of fields, so a
    /// field added later cannot silently go uncompared. Mirrors
    /// `purge_project_dry_run_reports_the_same_counts_a_real_purge_would` one
    /// level up, at workspace granularity.
    #[test]
    fn delete_workspace_dry_run_reports_the_same_counts_a_real_delete_would() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let (_sid, page_id) = seed_session(&mut conn, ws, proj, "canaryws");
        let prepared = open_managed_run(&mut conn, &ws, &proj);
        store_embeddings(
            &mut conn,
            &[EmbeddingWrite {
                page_id,
                vector_bytes: vec![0u8; 4],
                provider: "test".into(),
                model: "model".into(),
                dim: 1,
            }],
        )
        .unwrap();

        let preview = delete_workspace(&mut conn, &ws, true, Compaction::Skip, PurgeMode::Preview)
            .expect("a dry run must not error");
        assert_eq!(preview.projects_deleted, 1);
        assert_eq!(preview.pages_deleted, 1);
        assert_eq!(preview.sessions_deleted, 1);
        assert_eq!(preview.observations_deleted, 1);
        assert_eq!(preview.embeddings_deleted, 1);
        assert_eq!(preview.workstreams_deleted, 1);
        assert_eq!(preview.managed_runs_deleted, 1);
        assert_eq!(
            preview.workstream_ids,
            vec![prepared.workstream_id.to_string()]
        );
        assert!(!preview.compacted, "a rolled-back run never reclaims bytes");

        let real = delete_workspace(&mut conn, &ws, true, Compaction::Skip, PurgeMode::Commit)
            .expect("the confirmed delete must still succeed after the preview");
        assert_eq!(
            real, preview,
            "the dry run's whole summary must match what the confirmed run actually deletes \
             (both ran with the same Compaction::Skip, so `compacted` agrees too)"
        );
    }

    /// Bite check: every table's row count must be identical before and
    /// after a [`PurgeMode::Preview`] run of `delete_workspace` — including
    /// `workspaces` itself and `purged_scopes`, the two tables a confirmed
    /// delete's own transaction writes to directly (`delete_workspace`, unlike
    /// `purge_project`, writes no `audit_log` row at all, so that table's
    /// count is trivially unchanged either way and is included here only for
    /// parity with the other bite checks). If `Preview` ever fell through to
    /// the `Commit` path's `DELETE` / tombstone insert, this is the test that
    /// would catch it. Mirrors `purge_project_dry_run_changes_nothing`.
    #[test]
    fn delete_workspace_dry_run_changes_nothing() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let prepared = open_managed_run(&mut conn, &ws, &proj);
        seed_workstream_event(&conn, &prepared.workstream_id, "canaryevt");
        seed_session(&mut conn, ws, proj, "canaryws");

        let before = row_snapshot(&conn);

        let preview = delete_workspace(
            &mut conn,
            &ws,
            true, // force: a live managed run and a project sit under this workspace
            Compaction::Skip,
            PurgeMode::Preview,
        )
        .expect("a dry run must not error even with a live managed run");
        assert!(preview.pages_deleted >= 1);
        assert!(preview.observations_deleted >= 1);
        assert_eq!(preview.workstreams_deleted, 1);
        assert_eq!(preview.managed_runs_deleted, 1);

        let after = row_snapshot(&conn);
        assert_eq!(
            before, after,
            "a dry run must leave every table's row count unchanged, including workspaces itself"
        );
    }

    /// The mirror of the incident this whole feature guards against, one
    /// level up from `purge_project_counts_collateral_damage_in_another_project`:
    /// deleting a workspace reaches OUT and takes rows from a *different*
    /// workspace. `observations.session_id` is `ON DELETE CASCADE` (V01) with
    /// no regard for the observation's own `workspace_id`, and
    /// `handoffs.from_session_id` / `accepted_by_session` are `ON DELETE SET
    /// NULL` (V02) — neither of which the plain
    /// `observations_deleted`/`handoffs_deleted` counts (by `workspace_id =
    /// W`) can see, because these rows belong to a different workspace.
    #[test]
    fn delete_workspace_dry_run_and_confirmed_delete_both_report_collateral_damage_in_another_workspace()
     {
        let (_tmp, mut conn, doomed_ws, doomed_proj) = fresh_db();
        let (sid, _page) = seed_session(&mut conn, doomed_ws, doomed_proj, "doomed-owner");

        let other_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let other_proj = get_or_create_project(&mut conn, &other_ws, "other-proj", None).unwrap();

        // Collateral observation: session lives in `doomed_ws`, observation is
        // stamped into `other_ws`.
        let collateral_obs = NewObservation {
            session_id: sid,
            workspace_id: other_ws,
            project_id: other_proj,
            kind: ObservationKind::UserPrompt,
            extension: None,
            source_event: None,
            title: "collateral".into(),
            body: "obs-collateral".into(),
            importance: 5,

            occurred_at: None,
            file_path: None,
            trust_class: None,
        };
        insert_observation(&mut conn, &collateral_obs).unwrap();

        // Collateral handoff: lives in `other_ws`, authored by the `doomed_ws`
        // session.
        insert_handoff(
            &mut conn,
            &NewHandoff {
                workspace_id: other_ws,
                project_id: other_proj,
                from_session_id: Some(sid),
                from_agent: ai_memory_core::AgentKind::ClaudeCode,
                to_agent: None,
                cwd: None,
                summary: "collateral handoff".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();

        let preview = delete_workspace(
            &mut conn,
            &doomed_ws,
            true,
            Compaction::Skip,
            PurgeMode::Preview,
        )
        .expect("a dry run must not error");
        assert_eq!(preview.collateral_observations_deleted, 1);
        assert_eq!(preview.collateral_handoffs_denulled, 1);

        let confirmed = delete_workspace(
            &mut conn,
            &doomed_ws,
            true,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect("the confirmed delete must still succeed after the preview");
        assert_eq!(confirmed.collateral_observations_deleted, 1);
        assert_eq!(confirmed.collateral_handoffs_denulled, 1);

        // `other_ws` survives as a workspace; only the collateral rows are
        // affected.
        let other_ws_still: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM workspaces WHERE id = ?1",
                rusqlite::params![other_ws.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(other_ws_still, 1, "the other workspace must survive");
        let observations_left = count(&conn, "SELECT COUNT(*) FROM observations");
        assert_eq!(
            observations_left, 0,
            "the collateral observation in `other_ws` must actually be gone"
        );
        let from_session_id: Option<Vec<u8>> = conn
            .query_row(
                "SELECT from_session_id FROM handoffs WHERE workspace_id = ?1",
                rusqlite::params![other_ws.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            from_session_id.is_none(),
            "the handoff's from_session_id must be nulled, not the row deleted"
        );
    }

    /// The premise of #549: after a large delete the space is *not* returned
    /// to the filesystem — SQLite keeps the pages on its freelist for reuse.
    /// `compact` is what gives them back, without deleting anything itself.
    ///
    /// Deliberately paired assertions rather than one: the first pins that
    /// there is a backlog to reclaim (otherwise the second could pass on an
    /// empty database and prove nothing), the second that compaction reclaims
    /// it.
    #[test]
    fn compact_returns_free_pages_that_a_delete_left_behind() {
        let (_tmp, mut conn, ws, proj) = fresh_db();

        // Enough rows that the freelist is unambiguous rather than noise.
        for i in 0..400 {
            upsert_page(
                &mut conn,
                &page(ws, proj, &format!("notes/{i}.md"), &"padding ".repeat(256)),
            )
            .unwrap();
        }
        conn.execute("DELETE FROM pages", []).unwrap();

        let before = database_bytes(&conn).unwrap();
        let freelist: i64 = conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap();
        assert!(
            freelist > 0,
            "the delete must leave a freelist, or this test proves nothing"
        );

        let summary = compact(&mut conn).unwrap();

        assert_eq!(summary.bytes_before, before);
        assert!(
            summary.bytes_after < summary.bytes_before,
            "compaction must shrink the file: {} -> {}",
            summary.bytes_before,
            summary.bytes_after
        );
        assert_eq!(
            summary.bytes_reclaimed(),
            summary.bytes_before - summary.bytes_after
        );
        let after_freelist: i64 = conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            after_freelist, 0,
            "the freelist is gone, not merely smaller"
        );
    }

    /// Compaction deletes nothing. Worth a test of its own: the operation is
    /// reachable from an admin route and shares its implementation with the
    /// destructive commands' `--compact`, so "it only reclaims" is a property
    /// someone could break without noticing.
    #[test]
    fn compact_preserves_every_row_and_keeps_the_index_searchable() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        seed_session(&mut conn, ws, proj, "survivor");
        let pages_before = count(&conn, "SELECT COUNT(*) FROM pages");
        let obs_before = count(&conn, "SELECT COUNT(*) FROM observations");

        compact(&mut conn).unwrap();

        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pages"), pages_before);
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM observations"),
            obs_before
        );
        assert_eq!(
            count(
                &conn,
                "SELECT COUNT(*) FROM observations_fts \
                 WHERE observations_fts MATCH '\"obs-survivor\"'"
            ),
            1,
            "the rebuilt index still finds the surviving session"
        );
    }

    /// A `VACUUM` can leave the file marginally larger when defragmentation
    /// costs more than the pages it released. That is zero reclaimed, not a
    /// wrapped-around u64.
    #[test]
    fn bytes_reclaimed_saturates_instead_of_underflowing() {
        let grew = CompactSummary {
            bytes_before: 1_000,
            bytes_after: 1_200,
        };
        assert_eq!(grew.bytes_reclaimed(), 0);
    }

    /// #387, the reporter's reproduction: after purging one session by UUID,
    /// its rows are gone from every table that held them.
    #[test]
    fn purge_session_removes_the_session_and_everything_derived_from_it() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let (sid, _page) = seed_session(&mut conn, ws, proj, "target");
        let recovery_key = format!("recovery_{}", "a".repeat(55));
        conn.execute(
            "INSERT INTO ingest_keys \
             (project_id, key, seen_at, completed_at, session_id, recovery_retained) \
             VALUES (?1, ?2, 1, 1, ?3, 1)",
            params![proj.as_bytes(), recovery_key, sid.as_bytes()],
        )
        .unwrap();

        let summary = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();

        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM sessions"),
            0,
            "sessions=0"
        );
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM observations"),
            0,
            "observations=0"
        );
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pages"), 0, "pages=0");
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM ingest_keys"),
            0,
            "session-bound recovery keys cascade with the purged session"
        );
        assert_eq!(summary.observations_deleted, 1);
        assert_eq!(summary.pages_deleted, 1);
        assert_eq!(
            summary.removed_paths,
            vec![PagePath::new("sessions/target.md").unwrap()]
        );
    }

    /// A session page as its writers stamp it (synth, consolidator): the
    /// frontmatter names the session, and OKF derives `sources` from that.
    fn session_page(ws: WorkspaceId, proj: ProjectId, sid: SessionId, body: &str) -> NewPage {
        let mut generated = page(ws, proj, &format!("sessions/{sid}.md"), body);
        generated.frontmatter_json = serde_json::json!({"session_id": sid.to_string()});
        generated
    }

    #[test]
    fn purge_session_removes_older_summary_versions_without_deleting_prior_manual_page() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        let path = format!("sessions/{sid}.md");
        let manual = upsert_page(&mut conn, &page(ws, proj, &path, "manual")).unwrap();
        begin_session(&mut conn, &hook_session(sid, ws, proj, None)).unwrap();

        let mut latest = None;
        for version in 1..=3 {
            let generated = session_page(ws, proj, sid, &format!("summary {version}"));
            latest = Some(upsert_page(&mut conn, &generated).unwrap());
        }
        end_session(&mut conn, &sid, latest.as_ref()).unwrap();

        let preview = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Preview,
        )
        .unwrap();

        let summary = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        assert_eq!(summary.pages_deleted, 3);
        // The manual version survives, but as history: nothing is latest at
        // the path any more, so its wiki file is unlinked with the summary.
        assert_eq!(summary.removed_paths, vec![PagePath::new(path).unwrap()]);
        // The preview must have predicted the same path, without deleting
        // anything: `removed_paths` is computed by excluding this purge's
        // own page ids from the live rows at each path, not by re-querying
        // `is_latest` after a `DELETE` that a preview never issues.
        assert_eq!(preview.removed_paths, summary.removed_paths);
        let survivor: (Vec<u8>, bool) = conn
            .query_row("SELECT id, is_latest FROM pages", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(survivor, (manual.as_bytes().to_vec(), false));
    }

    #[test]
    fn disk_reindex_checks_purge_and_surviving_version_ownership() {
        for (label, manual_before, manual_after, incoming_owned, blocked) in [
            ("owned leftover", false, false, true, true),
            ("legacy leftover", false, false, false, true),
            ("older manual is not live", true, false, false, true),
            ("live manual replacement", false, true, false, false),
            ("summary over live manual", false, true, true, true),
        ] {
            let (_tmp, mut conn, ws, proj) = fresh_db();
            let sid = SessionId::new();
            let path = format!("sessions/{sid}.md");
            begin_session(&mut conn, &hook_session(sid, ws, proj, None)).unwrap();
            if manual_before {
                upsert_page(&mut conn, &page(ws, proj, &path, "older manual")).unwrap();
            }
            let id = upsert_page(&mut conn, &session_page(ws, proj, sid, "summary")).unwrap();
            end_session(&mut conn, &sid, Some(&id)).unwrap();
            if manual_after {
                upsert_page(&mut conn, &page(ws, proj, &path, "manual survivor")).unwrap();
            }
            purge_session(
                &mut conn,
                ws,
                proj,
                sid,
                None,
                Compaction::Skip,
                PurgeMode::Commit,
            )
            .unwrap();
            let disk = if incoming_owned {
                session_page(ws, proj, sid, "rewritten summary")
            } else {
                page(ws, proj, &path, "rewritten manual")
            };
            let rows_before = count(&conn, "SELECT COUNT(*) FROM pages");
            let result = upsert_page_from_disk(&mut conn, &disk);
            if blocked {
                assert!(
                    matches!(result, Err(StoreError::SessionPurged(_))),
                    "{label}: {result:?}"
                );
                assert_eq!(
                    count(&conn, "SELECT COUNT(*) FROM pages"),
                    rows_before,
                    "{label}"
                );
            } else {
                assert!(result.is_ok(), "{label}: {result:?}");
            }
            // Tombstones are scoped; the same session id in a sibling project
            // and another session's path in this project remain writable.
            let sibling = get_or_create_project(&mut conn, &ws, "sibling", None).unwrap();
            assert!(
                upsert_page_from_disk(&mut conn, &session_page(ws, sibling, sid, "sibling"))
                    .is_ok()
            );
            assert!(
                upsert_page_from_disk(
                    &mut conn,
                    &session_page(ws, proj, SessionId::new(), "other session")
                )
                .is_ok()
            );
            let other_ws = get_or_create_workspace(&mut conn, "other-workspace").unwrap();
            let other_proj = get_or_create_project(&mut conn, &other_ws, "other", None).unwrap();
            assert!(
                upsert_page_from_disk(
                    &mut conn,
                    &session_page(other_ws, other_proj, sid, "other workspace")
                )
                .is_ok()
            );
            // A session_id on an ordinary content page has never made that
            // page the reserved session summary targeted by this gate.
            let mut note = page(ws, proj, "notes/ordinary.md", "ordinary");
            note.frontmatter_json = serde_json::json!({"session_id": sid.to_string()});
            assert!(upsert_page_from_disk(&mut conn, &note).is_ok());
        }
    }

    #[test]
    fn purge_session_keeps_later_manual_page_and_its_wiki_path() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        let path = format!("sessions/{sid}.md");
        begin_session(&mut conn, &hook_session(sid, ws, proj, None)).unwrap();
        let first = upsert_page(&mut conn, &session_page(ws, proj, sid, "summary")).unwrap();
        let middle_manual =
            upsert_page(&mut conn, &page(ws, proj, &path, "manual interim")).unwrap();
        let latest =
            upsert_page(&mut conn, &session_page(ws, proj, sid, "updated summary")).unwrap();
        end_session(&mut conn, &sid, Some(&latest)).unwrap();
        let manual = upsert_page(&mut conn, &page(ws, proj, &path, "manual rewrite")).unwrap();

        let preview = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Preview,
        )
        .unwrap();

        let summary = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        assert_eq!(summary.pages_deleted, 2);
        assert!(summary.removed_paths.is_empty());
        // The preview must agree: the later manual rewrite is still live at
        // this path, so neither run reports it as removed.
        assert_eq!(preview.removed_paths, summary.removed_paths);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pages"), 2);
        let survivor: (Vec<u8>, bool) = conn
            .query_row(
                "SELECT id, is_latest FROM pages WHERE is_latest = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(survivor, (manual.as_bytes().to_vec(), true));
        assert_ne!(first, manual);
        assert_ne!(middle_manual, manual);
    }

    /// A session page can exist while `summary_page_id` is NULL: the session
    /// has not ended, or a move cleared the link. Its pages are still the
    /// session's and must go with it.
    #[test]
    fn purge_session_removes_pages_of_a_session_without_a_recorded_summary() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        begin_session(&mut conn, &hook_session(sid, ws, proj, None)).unwrap();
        upsert_page(&mut conn, &session_page(ws, proj, sid, "checkpoint 1")).unwrap();
        upsert_page(&mut conn, &session_page(ws, proj, sid, "checkpoint 2")).unwrap();

        let summary = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        assert_eq!(summary.pages_deleted, 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pages"), 0);
        assert_eq!(
            summary.removed_paths,
            vec![PagePath::new(format!("sessions/{sid}.md")).unwrap()]
        );
    }

    /// The OKF migration conformed only latest rows, so a version superseded
    /// before it ran carries `session_id` but no derived `sources`.
    #[test]
    fn purge_session_removes_summary_versions_written_before_okf_sources() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        begin_session(&mut conn, &hook_session(sid, ws, proj, None)).unwrap();
        let old = upsert_page(&mut conn, &session_page(ws, proj, sid, "old summary")).unwrap();
        conn.execute(
            "UPDATE pages SET frontmatter_json = json_remove(frontmatter_json, '$.sources') \
             WHERE id = ?1",
            params![old.as_bytes()],
        )
        .unwrap();
        let latest = upsert_page(&mut conn, &session_page(ws, proj, sid, "new summary")).unwrap();
        end_session(&mut conn, &sid, Some(&latest)).unwrap();

        let summary = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        assert_eq!(summary.pages_deleted, 2);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pages"), 0);
    }

    /// The blast radius must stop at the session. A sibling session in the
    /// same project keeps every row it owns.
    #[test]
    fn purge_session_leaves_a_sibling_session_in_the_same_project_intact() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let (target, _) = seed_session(&mut conn, ws, proj, "target");
        let (keep, keep_page) = seed_session(&mut conn, ws, proj, "keep");

        purge_session(
            &mut conn,
            ws,
            proj,
            target,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();

        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sessions"), 1);
        let survivor: Vec<u8> = conn
            .query_row("SELECT id FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(survivor, keep.as_bytes().to_vec(), "the sibling survived");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM observations"), 1);
        let body: String = conn
            .query_row("SELECT body FROM observations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(body, "obs-keep");
        let page_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages WHERE id = ?1",
                [keep_page.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(page_rows, 1, "the sibling's page survived");
    }

    /// A session id is not authority over another scope. Naming the wrong
    /// project must fail closed and delete nothing.
    #[test]
    fn purge_session_refuses_a_session_from_another_project_and_deletes_nothing() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let (sid, _) = seed_session(&mut conn, ws, proj, "target");

        let err = purge_session(
            &mut conn,
            ws,
            other,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect_err("a session outside the named project must not be purgeable");
        assert!(matches!(err, StoreError::NotFound(_)), "got {err:?}");

        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM sessions"),
            1,
            "nothing deleted"
        );
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM observations"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM pages"), 1);
    }

    /// Same containment across workspaces.
    #[test]
    fn purge_session_refuses_a_session_from_another_workspace() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let ws2 = get_or_create_workspace(&mut conn, "second").unwrap();
        let proj2 = get_or_create_project(&mut conn, &ws2, "scratch", None).unwrap();
        let (sid, _) = seed_session(&mut conn, ws, proj, "target");

        let err = purge_session(
            &mut conn,
            ws2,
            proj2,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect_err("cross-workspace purge must be refused");
        assert!(matches!(err, StoreError::NotFound(_)));
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sessions"), 1);
    }

    /// Two projects can hold the same `sessions/<uuid>.md` path. Deleting by
    /// path would take the other one; deleting by id must not.
    #[test]
    fn purge_session_does_not_delete_an_identically_pathed_page_in_another_project() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let (sid, _) = seed_session(&mut conn, ws, proj, "shared");
        let twin = upsert_page(
            &mut conn,
            &page(ws, other, "sessions/shared.md", "page-elsewhere"),
        )
        .unwrap();

        purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();

        let survived: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages WHERE id = ?1",
                [twin.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            survived, 1,
            "a same-path page in another project must survive a purge by id"
        );
    }

    /// Insert one open handoff. `manual` writes `from_session_id = NULL`,
    /// which is what makes a handoff exempt from the automatic sweep.
    fn seed_handoff(
        conn: &Connection,
        ws: WorkspaceId,
        proj: ProjectId,
        cwd: Option<&str>,
        manual: bool,
        owner: Option<&str>,
        created_at: i64,
    ) -> Vec<u8> {
        let id = uuid::Uuid::now_v7().as_bytes().to_vec();
        let from_session: Option<Vec<u8>> = if manual {
            None
        } else {
            Some(SessionId::new().as_bytes().to_vec())
        };
        // An auto handoff needs a real session row for the FK.
        if let Some(sid) = &from_session {
            conn.execute(
                "INSERT INTO sessions (id, workspace_id, project_id, agent_kind, started_at, \
                 actor_user) VALUES (?1, ?2, ?3, 'codex', 1, ?4)",
                rusqlite::params![&sid[..], ws.as_bytes(), proj.as_bytes(), owner],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO handoffs (id, workspace_id, project_id, from_session_id, from_agent, \
             summary, state, created_at, cwd, owner_user) \
             VALUES (?1, ?2, ?3, ?4, 'codex', 'baton', 'open', ?5, ?6, ?7)",
            rusqlite::params![
                &id[..],
                ws.as_bytes(),
                proj.as_bytes(),
                from_session,
                created_at,
                cwd,
                owner
            ],
        )
        .unwrap();
        id
    }

    fn open_handoffs(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM handoffs WHERE state = 'open'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// #513: the leftover backlog is made of exactly the handoffs the
    /// automatic sweep exempts — manual ones and ones from a non-matching
    /// cwd. An operator-driven bulk expiry has to clear those, or it clears
    /// nothing at all.
    #[test]
    fn expire_open_handoffs_clears_the_handoffs_the_auto_sweep_exempts() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        seed_handoff(&conn, ws, proj, Some("/work/a"), true, None, 100);
        seed_handoff(&conn, ws, proj, Some("/elsewhere"), false, None, 200);
        seed_handoff(&conn, ws, proj, Some("/work/a"), false, None, 300);
        assert_eq!(open_handoffs(&conn), 3, "precondition");

        let expired =
            expire_open_handoffs(&mut conn, &ws, &proj, &OwnerFilter::Any, None, None).unwrap();

        assert_eq!(expired, 3, "every open handoff in scope is cleared");
        assert_eq!(open_handoffs(&conn), 0);
    }

    /// It is a state change, not a delete: the summary and provenance survive
    /// so an operator can still see what was cleared.
    #[test]
    fn expire_open_handoffs_preserves_the_rows_it_expires() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        seed_handoff(&conn, ws, proj, Some("/work/a"), true, None, 100);

        expire_open_handoffs(&mut conn, &ws, &proj, &OwnerFilter::Any, None, None).unwrap();

        let (state, summary): (String, String) = conn
            .query_row("SELECT state, summary FROM handoffs", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(state, "expired");
        assert_eq!(summary, "baton", "content is not destroyed");
    }

    /// `--older-than` lets an operator clear a backlog without touching a
    /// handoff created moments ago.
    #[test]
    fn expire_open_handoffs_respects_the_age_cutoff() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        seed_handoff(&conn, ws, proj, None, true, None, 100);
        seed_handoff(&conn, ws, proj, None, true, None, 5_000);

        let expired =
            expire_open_handoffs(&mut conn, &ws, &proj, &OwnerFilter::Any, Some(1_000), None)
                .unwrap();

        assert_eq!(expired, 1, "only the older one");
        assert_eq!(open_handoffs(&conn), 1);
    }

    /// Scope containment: another project's backlog is untouched.
    #[test]
    fn expire_open_handoffs_does_not_cross_project_boundaries() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        seed_handoff(&conn, ws, proj, None, true, None, 100);
        seed_handoff(&conn, ws, other, None, true, None, 100);

        let expired =
            expire_open_handoffs(&mut conn, &ws, &proj, &OwnerFilter::Any, None, None).unwrap();

        assert_eq!(expired, 1);
        assert_eq!(
            open_handoffs(&conn),
            1,
            "the other project's handoff survives"
        );
    }

    /// Owner scoping: expiring as one user must not clear another's baton.
    #[test]
    fn expire_open_handoffs_leaves_another_owners_baton_alone() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        seed_handoff(&conn, ws, proj, None, true, Some("user:alice"), 100);
        seed_handoff(&conn, ws, proj, None, true, Some("user:bob"), 100);
        seed_handoff(&conn, ws, proj, None, true, None, 100);

        let expired = expire_open_handoffs(
            &mut conn,
            &ws,
            &proj,
            &OwnerFilter::User("user:alice".into()),
            None,
            None,
        )
        .unwrap();

        assert_eq!(expired, 2, "alice's own plus the shared one");
        let remaining: String = conn
            .query_row(
                "SELECT owner_user FROM handoffs WHERE state = 'open'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining, "user:bob");
    }

    /// Already-accepted handoffs are history, not backlog.
    #[test]
    fn expire_open_handoffs_does_not_touch_accepted_ones() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        conn.execute(
            "INSERT INTO handoffs (id, workspace_id, project_id, from_agent, summary, state, \
             created_at) VALUES (?1, ?2, ?3, 'codex', 'done', 'accepted', 1)",
            rusqlite::params![
                &uuid::Uuid::now_v7().as_bytes()[..],
                ws.as_bytes(),
                proj.as_bytes()
            ],
        )
        .unwrap();

        let expired =
            expire_open_handoffs(&mut conn, &ws, &proj, &OwnerFilter::Any, None, None).unwrap();
        assert_eq!(expired, 0);
        let state: String = conn
            .query_row("SELECT state FROM handoffs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(state, "accepted", "an accepted handoff is not backlog");
    }

    // A turn checkpoint refreshes only its own session's unclaimed baton in
    // the same scope and owner bucket (invariant #16): a claimed baton,
    // another session's, a manual one, another operator's bucket and another
    // project all survive. The refreshed baton keeps its id, and a checkpoint
    // that arrives after the session ended touches nothing.
    #[test]
    fn checkpoint_session_handoff_refreshes_only_the_live_sessions_own_baton() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other_proj = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &session).unwrap();
        let other_session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &other_session).unwrap();
        let baton =
            |from: Option<SessionId>, project: ProjectId, owner: &str, cwd: &str| NewHandoff {
                workspace_id: ws,
                project_id: project,
                from_session_id: from,
                from_agent: AgentKind::OpenCode,
                to_agent: None,
                cwd: Some(cwd.into()),
                summary: format!("{cwd} baton"),
                open_questions: Vec::new(),
                next_steps: Vec::new(),
                files_touched: Vec::new(),
                owner_user: Some(owner.into()),
            };
        let first = checkpoint_session_handoff(
            &mut conn,
            &baton(Some(session.id), proj, "user:alice", "/turn/1"),
        )
        .unwrap()
        .expect("a live session publishes its baton");
        let claimed = insert_handoff(
            &mut conn,
            &baton(Some(session.id), proj, "user:alice", "/claimed"),
        )
        .unwrap();
        conn.execute(
            "UPDATE handoffs SET state = 'accepted' WHERE id = ?1",
            params![claimed.as_bytes()],
        )
        .unwrap();
        let survivors = [
            claimed,
            insert_handoff(
                &mut conn,
                &baton(Some(other_session.id), proj, "user:alice", "/sibling"),
            )
            .unwrap(),
            insert_handoff(&mut conn, &baton(None, proj, "user:alice", "/manual")).unwrap(),
            insert_handoff(
                &mut conn,
                &baton(Some(session.id), proj, "user:bob", "/bob"),
            )
            .unwrap(),
            insert_handoff(
                &mut conn,
                &baton(Some(session.id), other_proj, "user:alice", "/elsewhere"),
            )
            .unwrap(),
        ];

        let second = checkpoint_session_handoff(
            &mut conn,
            &baton(Some(session.id), proj, "user:alice", "/turn/2"),
        )
        .unwrap();

        assert_eq!(second, Some(first), "the live baton is refreshed in place");
        let (state, summary): (String, String) = conn
            .query_row(
                "SELECT state, summary FROM handoffs WHERE id = ?1",
                params![first.as_bytes()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (state.as_str(), summary.as_str()),
            ("open", "/turn/2 baton")
        );
        for survivor in survivors {
            let untouched: bool = conn
                .query_row(
                    "SELECT summary NOT LIKE '/turn/%' FROM handoffs WHERE id = ?1",
                    params![survivor.as_bytes()],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(untouched);
        }
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM handoffs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 6, "no expired row per turn");

        let wrong_scope = checkpoint_session_handoff(
            &mut conn,
            &baton(Some(session.id), other_proj, "user:alice", "/turn/3"),
        );
        assert!(matches!(wrong_scope, Err(StoreError::InvalidState(_))));

        end_session(&mut conn, &session.id, None).unwrap();
        let late = checkpoint_session_handoff(
            &mut conn,
            &baton(Some(session.id), proj, "user:alice", "/late"),
        )
        .unwrap();
        assert_eq!(late, None, "a checkpoint after the end touches nothing");
        let summary: String = conn
            .query_row(
                "SELECT summary FROM handoffs WHERE id = ?1",
                params![first.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(summary, "/turn/2 baton");
    }

    fn session_baton(
        ws: WorkspaceId,
        proj: ProjectId,
        from: Option<SessionId>,
        cwd: &str,
        summary: &str,
    ) -> NewHandoff {
        NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: from,
            from_agent: AgentKind::Codex,
            to_agent: None,
            cwd: Some(cwd.into()),
            summary: summary.into(),
            open_questions: Vec::new(),
            next_steps: Vec::new(),
            files_touched: Vec::new(),
            owner_user: Some("user:alice".into()),
        }
    }

    fn handoff_state(conn: &Connection, id: &HandoffId) -> String {
        conn.query_row(
            "SELECT state FROM handoffs WHERE id = ?1",
            params![id.as_bytes()],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn open_handoff_summaries(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT summary FROM handoffs WHERE state = 'open' ORDER BY summary")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    // #2012: a session that wrapped up with `memory_handoff_begin` ends
    // without a template baton beside it, and its turn checkpoints write none
    // while that explicit handoff is open. A session with no explicit handoff
    // still gets its baton, and once the explicit one is claimed the session's
    // later checkpoints publish again.
    #[test]
    fn an_open_explicit_handoff_replaces_the_sessions_template_baton() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let owner = OwnerFilter::User("user:alice".into());
        let admit = |conn: &mut Connection, session: &NewSession| {
            admitted_session(
                admit_hook_session_event(
                    conn,
                    session,
                    &hook_observation(session),
                    &owner,
                    None,
                    None,
                    None,
                )
                .unwrap(),
            )
        };
        let wrapped = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        let wrapped_guard = admit(&mut conn, &wrapped);
        let plain = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        let plain_guard = admit(&mut conn, &plain);

        let explicit = insert_manual_handoff(
            &mut conn,
            &session_baton(ws, proj, Some(wrapped.id), "/repo", "explicit"),
        )
        .unwrap();
        assert_eq!(
            checkpoint_session_handoff(
                &mut conn,
                &session_baton(ws, proj, Some(wrapped.id), "/repo", "checkpoint"),
            )
            .unwrap(),
            None,
            "a turn checkpoint keeps the open explicit handoff instead",
        );
        assert_eq!(
            end_admitted_session_with_handoff(
                &mut conn,
                &wrapped_guard,
                None,
                &session_baton(ws, proj, Some(wrapped.id), "/repo", "template"),
                None,
            )
            .unwrap(),
            None,
            "the session ends without a template baton",
        );
        let ended: bool = conn
            .query_row(
                "SELECT ended_at IS NOT NULL FROM sessions WHERE id = ?1",
                params![wrapped.id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(ended, "the end itself still lands");
        assert_eq!(handoff_state(&conn, &explicit), "open");

        let plain_baton = end_admitted_session_with_handoff(
            &mut conn,
            &plain_guard,
            None,
            &session_baton(ws, proj, Some(plain.id), "/other", "plain template"),
            None,
        )
        .unwrap();
        assert!(
            plain_baton.is_some(),
            "another session's explicit handoff does not suppress this one's baton",
        );
        assert_eq!(
            open_handoff_summaries(&conn),
            vec!["explicit".to_owned(), "plain template".to_owned()],
        );

        let live = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &live).unwrap();
        let live_explicit = insert_manual_handoff(
            &mut conn,
            &session_baton(ws, proj, Some(live.id), "/live", "live explicit"),
        )
        .unwrap();
        conn.execute(
            "UPDATE handoffs SET state = 'accepted' WHERE id = ?1",
            params![live_explicit.as_bytes()],
        )
        .unwrap();
        assert!(
            checkpoint_session_handoff(
                &mut conn,
                &session_baton(ws, proj, Some(live.id), "/live", "later turn"),
            )
            .unwrap()
            .is_some(),
            "work after a claimed explicit handoff gets a baton again",
        );
    }

    // #2012: writing an explicit handoff retires its own session's open
    // automatic batons, and nothing else: another open session's baton, the
    // session's baton in another project and a claimed one all stay as they were.
    #[test]
    fn an_explicit_handoff_retires_only_its_own_sessions_automatic_batons() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other_proj = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &session).unwrap();
        let sibling = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &sibling).unwrap();

        let own = checkpoint_session_handoff(
            &mut conn,
            &session_baton(ws, proj, Some(session.id), "/repo", "own checkpoint"),
        )
        .unwrap()
        .unwrap();
        let siblings = checkpoint_session_handoff(
            &mut conn,
            &session_baton(ws, proj, Some(sibling.id), "/repo", "sibling checkpoint"),
        )
        .unwrap()
        .unwrap();
        let elsewhere = insert_handoff(
            &mut conn,
            &session_baton(ws, other_proj, Some(session.id), "/repo", "elsewhere"),
        )
        .unwrap();

        insert_manual_handoff(
            &mut conn,
            &session_baton(ws, proj, Some(session.id), "/repo", "explicit"),
        )
        .unwrap();

        assert_eq!(handoff_state(&conn, &own), "expired");
        assert_eq!(handoff_state(&conn, &siblings), "open");
        assert_eq!(handoff_state(&conn, &elsewhere), "open");

        // Without a source session an explicit handoff retires nothing.
        insert_manual_handoff(&mut conn, &session_baton(ws, proj, None, "/repo", "bare")).unwrap();
        assert_eq!(handoff_state(&conn, &siblings), "open");
    }

    // #2014: an explicit handoff that records its session stays manual. A
    // later automatic baton from the same cwd and the sweep after claiming one
    // both leave it open, which they would do to an automatic baton.
    #[test]
    fn an_explicit_handoff_with_a_session_is_never_swept_as_automatic() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let source = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &source).unwrap();
        end_session(&mut conn, &source.id, None).unwrap();
        let explicit = insert_manual_handoff(
            &mut conn,
            &session_baton(ws, proj, Some(source.id), "/repo", "explicit"),
        )
        .unwrap();
        let control = insert_handoff(
            &mut conn,
            &session_baton(ws, proj, Some(source.id), "/repo", "automatic"),
        )
        .unwrap();

        let later = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &later).unwrap();
        end_session(&mut conn, &later.id, None).unwrap();
        let newest = insert_handoff(
            &mut conn,
            &session_baton(ws, proj, Some(later.id), "/repo", "newest"),
        )
        .unwrap();
        assert_eq!(
            handoff_state(&conn, &control),
            "expired",
            "control: the same-cwd sweep retires an automatic baton",
        );
        assert_eq!(handoff_state(&conn, &explicit), "open");

        let receiver = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &receiver).unwrap();
        assert!(
            accept_handoff(
                &mut conn,
                &HandoffAcceptance {
                    handoff_id: newest,
                    workspace_id: ws,
                    project_id: proj,
                    accepting_agent: AgentKind::Codex,
                    accepting_session: Some(receiver.id),
                    accepting_user: Some("user:alice".into()),
                    owner_filter: OwnerFilter::User("user:alice".into()),
                    receiving_cwd: Some("/repo".into()),
                },
            )
            .unwrap()
        );
        assert_eq!(handoff_state(&conn, &explicit), "open");
    }

    fn embed_failure_rows(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM page_embed_failures", [], |r| r.get(0))
            .unwrap()
    }

    /// #528: a failed embed left nothing durable — the inline path warned and
    /// returned success, and the backfill's warnings died with the container.
    #[test]
    fn a_failed_embed_is_recorded_with_its_reason_and_detail() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let page_id = upsert_page(&mut conn, &page(ws, proj, "notes/a.md", "body")).unwrap();

        record_embed_failure(
            &conn,
            &page_id,
            EmbedOutcome::Failed,
            Some("400 empty Part"),
        )
        .unwrap();

        let (outcome, detail): (String, Option<String>) = conn
            .query_row(
                "SELECT outcome, detail FROM page_embed_failures WHERE page_id = ?1",
                [page_id.as_bytes()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(outcome, "failed");
        assert_eq!(detail.as_deref(), Some("400 empty Part"));
    }

    /// A success must write nothing here — the `page_embeddings` row already
    /// records it, and the reporter's first constraint was no extra write on
    /// the hot path.
    #[test]
    fn a_successful_embed_writes_no_failure_row() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let page_id = upsert_page(&mut conn, &page(ws, proj, "notes/a.md", "body")).unwrap();

        store_embedding(&mut conn, &page_id, &[0_u8; 8], "p", "m", 2).unwrap();

        assert_eq!(embed_failure_rows(&conn), 0);
    }

    /// The second constraint: a global re-embed must not erase the history.
    #[test]
    fn a_later_successful_embed_preserves_the_failure_history() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let page_id = upsert_page(&mut conn, &page(ws, proj, "notes/a.md", "body")).unwrap();
        record_embed_failure(&conn, &page_id, EmbedOutcome::Failed, Some("boom")).unwrap();

        store_embedding(&mut conn, &page_id, &[0_u8; 8], "p", "m", 2).unwrap();

        assert_eq!(
            embed_failure_rows(&conn),
            1,
            "the record of what went wrong survives the repair"
        );
    }

    /// Re-attempting overwrites rather than accumulating: one row per page.
    #[test]
    fn repeated_failures_keep_only_the_latest_attempt() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let page_id = upsert_page(&mut conn, &page(ws, proj, "notes/a.md", "body")).unwrap();

        record_embed_failure(&conn, &page_id, EmbedOutcome::Failed, Some("first")).unwrap();
        record_embed_failure(&conn, &page_id, EmbedOutcome::SkippedEmpty, None).unwrap();

        assert_eq!(embed_failure_rows(&conn), 1);
        let outcome: String = conn
            .query_row("SELECT outcome FROM page_embed_failures", [], |r| r.get(0))
            .unwrap();
        assert_eq!(outcome, "skipped_empty", "latest attempt wins");
    }

    /// A provider error can carry a whole response body; the ledger says what
    /// happened, it does not archive it.
    #[test]
    fn failure_detail_is_truncated() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let page_id = upsert_page(&mut conn, &page(ws, proj, "notes/a.md", "body")).unwrap();
        let huge = "x".repeat(5_000);

        record_embed_failure(&conn, &page_id, EmbedOutcome::Failed, Some(&huge)).unwrap();

        let detail: String = conn
            .query_row("SELECT detail FROM page_embed_failures", [], |r| r.get(0))
            .unwrap();
        assert!(detail.chars().count() <= EMBED_FAILURE_DETAIL_MAX + 1);
        assert!(detail.ends_with('…'), "truncation is visible");
    }

    /// The ledger cannot outgrow the corpus: rows go with their page.
    #[test]
    fn a_failure_row_is_removed_with_its_page() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let page_id = upsert_page(&mut conn, &page(ws, proj, "notes/a.md", "body")).unwrap();
        record_embed_failure(&conn, &page_id, EmbedOutcome::Failed, None).unwrap();

        delete_page(
            &mut conn,
            ws,
            proj,
            &PagePath::new("notes/a.md").unwrap(),
            None,
        )
        .unwrap();

        assert_eq!(embed_failure_rows(&conn), 0);
    }

    /// A failure row is the *last unsuccessful attempt*, not proof the page is
    /// still broken. `status` must separate the two, or a page that failed
    /// once and recovered reads as an outstanding problem forever.
    #[test]
    fn status_separates_unresolved_embed_failures_from_recovered_ones() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let broken = upsert_page(&mut conn, &page(ws, proj, "notes/broken.md", "b")).unwrap();
        let recovered = upsert_page(&mut conn, &page(ws, proj, "notes/ok.md", "b")).unwrap();

        record_embed_failure(&conn, &broken, EmbedOutcome::Failed, Some("boom")).unwrap();
        record_embed_failure(&conn, &recovered, EmbedOutcome::SkippedEmpty, None).unwrap();
        store_embedding(&mut conn, &recovered, &[0_u8; 8], "p", "m", 2).unwrap();

        let unresolved: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM page_embed_failures f \
                 JOIN pages pg ON pg.id = f.page_id AND pg.is_latest = 1 \
                 LEFT JOIN page_embeddings pe ON pe.page_id = f.page_id \
                 WHERE pe.page_id IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let recovered_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM page_embed_failures f \
                 JOIN pages pg ON pg.id = f.page_id AND pg.is_latest = 1 \
                 JOIN page_embeddings pe ON pe.page_id = f.page_id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unresolved, 1, "only the page still lacking an embedding");
        assert_eq!(recovered_count, 1, "the repaired page is history");
    }

    /// Accepting a handoff does not make its text yours. Purging the
    /// accepting session must not destroy the authoring session's record.
    #[test]
    fn purge_session_deletes_authored_handoffs_but_not_accepted_ones() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let (author, _) = seed_session(&mut conn, ws, proj, "author");
        let (accepter, _) = seed_session(&mut conn, ws, proj, "accepter");
        conn.execute(
            "INSERT INTO handoffs (id, workspace_id, project_id, from_session_id, from_agent, \
             summary, state, created_at, accepted_by_session) \
             VALUES (?1, ?2, ?3, ?4, 'codex', 'authored-by-author', 'accepted', 1, ?5)",
            rusqlite::params![
                &uuid::Uuid::now_v7().as_bytes()[..],
                ws.as_bytes(),
                proj.as_bytes(),
                author.as_bytes(),
                accepter.as_bytes()
            ],
        )
        .unwrap();

        let summary = purge_session(
            &mut conn,
            ws,
            proj,
            accepter,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        assert_eq!(summary.handoffs_deleted, 0, "accepting is not authorship");
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM handoffs"),
            1,
            "the authoring session's handoff survives"
        );

        let summary = purge_session(
            &mut conn,
            ws,
            proj,
            author,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        assert_eq!(
            summary.handoffs_deleted, 1,
            "the author's handoff is removed"
        );
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM handoffs"), 0);
    }

    /// Purging a session that is already gone is NotFound, not a partial
    /// delete of whatever happens to match.
    #[test]
    fn purge_session_is_not_found_when_run_twice() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let (sid, _) = seed_session(&mut conn, ws, proj, "target");
        let (keep, _) = seed_session(&mut conn, ws, proj, "keep");

        purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        let err = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect_err("already gone");
        assert!(matches!(err, StoreError::NotFound(_)));
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM sessions"),
            1,
            "the second call left the surviving session alone"
        );
        let _ = keep;
    }

    /// Pins the advertised boundary. A purged session is unreachable through
    /// the API and through search, but its bytes are still in the database
    /// file until a `rebuild` + `VACUUM` — exactly as they are for any other
    /// SQLite delete. #387 promises the former and explicitly not the latter,
    /// and this test fails if someone changes that without revisiting the
    /// claim we make to operators.
    #[test]
    fn purge_session_is_unsearchable_but_does_not_claim_byte_level_removal() {
        let (tmp, mut conn, ws, proj) = fresh_db();
        let db_path = tmp.path().join("test.sqlite");
        let (sid, _) = seed_session(&mut conn, ws, proj, "target");
        let (_keep, _) = seed_session(&mut conn, ws, proj, "keep");

        purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();

        let gone: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM observations_fts WHERE observations_fts MATCH '\"obs-target\"'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(gone, 0, "the purged session is not searchable");
        let kept: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM observations_fts WHERE observations_fts MATCH '\"obs-keep\"'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kept, 1, "the sibling session is still searchable");

        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
        let bytes = std::fs::read(&db_path).unwrap();
        let still_on_disk = bytes.windows(10).any(|w| w == b"obs-target");
        assert!(
            still_on_disk,
            "documented boundary: purge is a logical delete. If this now fails, \
             byte-level removal was added and the #387 scope note, the CLI help \
             and the operator-facing docs all need updating to match."
        );
    }

    /// `reclaim_freed_pages` promises to rebuild *every* FTS5 index, which is
    /// what makes it safe for all three scopes to share one definition of
    /// "reclaimed". #548 established that a project or workspace delete
    /// cascades `workstream_events` out without firing the trigger that would
    /// drop its rows from `workstream_events_fts`, so an index left out of the
    /// batch keeps live entries for rows that no longer exist.
    ///
    /// The promise is checked against the schema rather than trusted. A new
    /// FTS index added later fails here, which routes whoever adds it into the
    /// decision — the alternative is that `--compact` silently skips it and
    /// text stays searchable after an operator asked for it to be reclaimed,
    /// with the response still reporting `compacted: true`.
    #[test]
    fn reclaim_rebuilds_every_fts_index_in_the_schema() {
        let (_tmp, conn, _ws, _proj) = fresh_db();
        let mut in_schema: Vec<String> = conn
            .prepare(
                "SELECT name FROM sqlite_master \
                 WHERE type = 'table' AND sql LIKE '%USING fts5%'",
            )
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        in_schema.sort();

        let mut declared: Vec<String> = ALL_FTS_INDEXES.iter().map(|s| (*s).to_owned()).collect();
        declared.sort();

        assert_eq!(
            in_schema, declared,
            "ALL_FTS_INDEXES is out of date. `reclaim_freed_pages` rebuilds only \
             what is listed there, so an FTS index missing from it survives a \
             --compact with entries for deleted rows still in it. Add the new \
             index, or exclude it deliberately here and say why."
        );
    }

    /// The opt-in half: `Compaction::Reclaim` must actually remove the bytes
    /// the default leaves behind. Paired with
    /// `purge_session_is_unsearchable_but_does_not_claim_byte_level_removal`,
    /// which asserts the opposite for the default, so the two together pin
    /// the difference between what we promise and what we offer.
    #[test]
    fn purge_session_with_reclaim_removes_the_bytes_from_the_file() {
        let (tmp, mut conn, ws, proj) = fresh_db();
        let db_path = tmp.path().join("test.sqlite");
        let (sid, _) = seed_session(&mut conn, ws, proj, "target");
        let (_keep, _) = seed_session(&mut conn, ws, proj, "keep");

        let summary = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Reclaim,
            PurgeMode::Commit,
        )
        .unwrap();
        assert!(summary.compacted, "the summary reports that VACUUM ran");

        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
        let bytes = std::fs::read(&db_path).unwrap();
        assert!(
            !bytes.windows(10).any(|w| w == b"obs-target"),
            "Reclaim must remove the purged text from the database file"
        );
        assert!(
            bytes.windows(8).any(|w| w == b"obs-keep"),
            "the surviving session's text is untouched by the compaction"
        );
    }

    /// Row counts of every table a real session purge touches, used to prove
    /// a dry run changed nothing. `purged_sessions` and `audit_log` are
    /// included deliberately: both are written inside the same transaction
    /// as the delete, so a rollback must take them back out too, not just
    /// the cascade.
    fn session_row_snapshot(conn: &Connection) -> Vec<(&'static str, i64)> {
        [
            "sessions",
            "observations",
            "handoffs",
            "pages",
            "page_embeddings",
            "auto_improve_runs",
            "auto_improve_rejections",
            "purged_sessions",
            "audit_log",
        ]
        .iter()
        .map(|table| {
            (
                *table,
                count(conn, &format!("SELECT COUNT(*) FROM {table}")),
            )
        })
        .collect()
    }

    /// A preview's counts come from the same `SELECT`s the confirmed path
    /// uses to decide what to delete, not a separately-maintained estimate,
    /// so a preview and the confirmed run right after it must agree exactly
    /// (barring a write landing in between, which neither this nor a real
    /// `--confirm`-less-then-`--confirm` operator workflow can rule out).
    ///
    /// Seeds one of everything `purge_session` touches — an authored
    /// handoff, a handoff only *accepted* (which must survive and must not
    /// count), and an auto-improve run with its own rejection row — and
    /// compares the whole [`PurgeSessionSummary`] (`PartialEq`-derived)
    /// rather than a hand-picked subset of fields, so a field added later
    /// that the preview forgets to compute is caught here instead of only in
    /// a narrower, field-by-field test.
    #[test]
    fn purge_session_dry_run_reports_the_same_counts_a_real_purge_would() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        // Built by hand, rather than through `seed_session`, so the session
        // stays open long enough to accept a handoff below — an ended
        // session cannot accept one, and `seed_session` ends it as its last
        // step. Ended further down, once the accept has happened.
        let sid = SessionId::new();
        let canary_session = hook_session(sid, ws, proj, None);
        begin_session(&mut conn, &canary_session).unwrap();
        let mut canary_obs = hook_observation(&canary_session);
        canary_obs.body = "obs-canary".into();
        insert_observation(&mut conn, &canary_obs).unwrap();
        let (other, _) = seed_session(&mut conn, ws, proj, "other-author");

        // A handoff this session authored: must be deleted.
        insert_handoff(
            &mut conn,
            &NewHandoff {
                workspace_id: ws,
                project_id: proj,
                from_session_id: Some(sid),
                from_agent: AgentKind::ClaudeCode,
                to_agent: None,
                cwd: None,
                summary: "authored by canary".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();

        // A handoff authored by a DIFFERENT session and only *accepted* by
        // this one: must survive, and must not count toward
        // `handoffs_deleted` (accepting is not authorship).
        let accepted_only = insert_handoff(
            &mut conn,
            &NewHandoff {
                workspace_id: ws,
                project_id: proj,
                from_session_id: Some(other),
                from_agent: AgentKind::ClaudeCode,
                to_agent: None,
                cwd: None,
                summary: "authored by other, accepted by canary".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();
        let mut claim = handoff_acceptance(accepted_only, ws, proj);
        claim.accepting_session = Some(sid);
        accept_handoff(&mut conn, &claim).unwrap();

        // Now end the session, with its own summary page — mirroring what
        // `seed_session` would have done, had the accept above not needed
        // the session to still be open.
        let canary_page = upsert_page(
            &mut conn,
            &page(ws, proj, "sessions/canary.md", "page-canary"),
        )
        .unwrap();
        end_session(&mut conn, &sid, Some(&canary_page)).unwrap();

        // An auto-improve run this session produced, plus a rejection row
        // that references it. `purge_session` deletes rejections
        // referencing a session's own runs explicitly, before the runs
        // themselves, rather than relying on `source_run_id`'s
        // `ON DELETE SET NULL` — see the `auto_improve_rejections` delete
        // loop below.
        let run_id = uuid::Uuid::now_v7();
        conn.execute(
            "INSERT INTO auto_improve_runs \
             (id, workspace_id, project_id, session_id, proposal_actor_json, created_at) \
             VALUES (?1, ?2, ?3, ?4, '{}', 1)",
            rusqlite::params![
                run_id.as_bytes(),
                ws.as_bytes(),
                proj.as_bytes(),
                sid.as_bytes()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO auto_improve_rejections \
             (id, workspace_id, project_id, reason, normalized_fingerprint, summary, \
              source_run_id, created_at) \
             VALUES (?1, ?2, ?3, 'duplicate', 'fp-canary', 'rejected proposal', ?4, 1)",
            rusqlite::params![
                &uuid::Uuid::now_v7().as_bytes()[..],
                ws.as_bytes(),
                proj.as_bytes(),
                run_id.as_bytes()
            ],
        )
        .unwrap();

        let preview = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Preview,
        )
        .expect("a dry run must not error");
        assert_eq!(preview.observations_deleted, 1);
        assert_eq!(preview.pages_deleted, 1);
        assert_eq!(
            preview.auto_improve_runs_deleted, 1,
            "the session's own run must be counted"
        );
        assert_eq!(
            preview.handoffs_deleted, 1,
            "only the authored handoff counts, not the accepted-only one"
        );
        assert_eq!(
            preview.removed_paths,
            vec![PagePath::new("sessions/canary.md").unwrap()]
        );
        assert!(!preview.compacted, "a rolled-back run never reclaims bytes");

        let real = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect("the confirmed purge must still succeed after the preview");
        assert_eq!(
            PurgeSessionSummary {
                compacted: false,
                ..real
            },
            preview,
            "the dry run's whole summary must match what the confirmed run actually deletes, \
             field for field"
        );

        // The accepted-only handoff survives the confirmed purge too.
        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM handoffs"),
            1,
            "the accepted-only handoff must survive the confirmed purge"
        );
    }

    /// Bite check: every table a real session purge touches, the tombstone,
    /// and the audit trail must all be identical before and after a
    /// [`PurgeMode::Preview`] run. If `Preview` ever fell through to the
    /// `Commit` path's `DELETE` / tombstone insert / audit insert, this is
    /// the test that would catch it.
    #[test]
    fn purge_session_dry_run_changes_nothing() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let (sid, _page) = seed_session(&mut conn, ws, proj, "canary");

        let before = session_row_snapshot(&conn);

        let preview = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Preview,
        )
        .expect("a dry run must not error");
        assert!(preview.observations_deleted >= 1);
        assert!(preview.pages_deleted >= 1);

        let after = session_row_snapshot(&conn);
        assert_eq!(
            before, after,
            "a dry run must leave every table a session purge touches unchanged"
        );
    }

    /// The same collateral shape [`purge_project`]'s preview guards against,
    /// one level down at session granularity: purging session `sid` (which
    /// lives in `proj`) also collaterally deletes an observation stamped
    /// into a *different* project (`observations.session_id` is `ON DELETE
    /// CASCADE`, V01, with no regard for the observation's own
    /// `project_id`), and orphans (nulls the session reference of, without
    /// deleting) a handoff that lives in that other project too
    /// (`handoffs.from_session_id`/`accepted_by_session` are `ON DELETE SET
    /// NULL`, V02). Neither shows up in the plain
    /// `observations_deleted`/`handoffs_deleted` counts, which is exactly
    /// why the two `collateral_*` fields exist.
    #[test]
    fn purge_session_counts_collateral_damage_in_another_project() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let (sid, _page) = seed_session(&mut conn, ws, proj, "owner");

        // Collateral observation: session lives in `proj`, observation is
        // stamped into `other`.
        let stray_observation = NewObservation {
            session_id: sid,
            workspace_id: ws,
            project_id: other,
            kind: ObservationKind::UserPrompt,
            extension: None,
            source_event: None,
            title: "stray".into(),
            body: "obs-in-other-project".into(),
            importance: 5,

            occurred_at: None,
            file_path: None,
            trust_class: None,
        };
        insert_observation(&mut conn, &stray_observation).unwrap();

        // Collateral handoff: lives in `other`, authored by the `proj`
        // session.
        insert_handoff(
            &mut conn,
            &NewHandoff {
                workspace_id: ws,
                project_id: other,
                from_session_id: Some(sid),
                from_agent: ai_memory_core::AgentKind::ClaudeCode,
                to_agent: None,
                cwd: None,
                summary: "handoff in other project".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();

        let preview = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Preview,
        )
        .expect("a preview must not error");
        assert_eq!(
            preview.collateral_observations_deleted, 1,
            "the observation in the other project must be counted as collateral"
        );
        assert_eq!(
            preview.collateral_handoffs_denulled, 1,
            "the handoff in the other project must be counted as collateral"
        );
        // The preview changed nothing: both rows are still exactly as
        // seeded.
        let obs_in_other: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM observations WHERE project_id = ?1",
                rusqlite::params![&other.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(obs_in_other, 1);

        let real = purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect("the confirmed purge must succeed");
        assert_eq!(real.collateral_observations_deleted, 1);
        assert_eq!(real.collateral_handoffs_denulled, 1);

        // The prediction must match what the cascade actually did: the
        // collateral observation is really gone from the other project...
        let obs_in_other_after: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM observations WHERE project_id = ?1",
                rusqlite::params![&other.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            obs_in_other_after, 0,
            "the collaterally-cascaded observation must actually be gone"
        );
        // ...and the handoff row itself survives (it belongs to `other`,
        // which was never purged) but its session reference is nulled, not
        // the row.
        let (handoffs_in_other, from_session_id): (i64, Option<Vec<u8>>) = conn
            .query_row(
                "SELECT COUNT(*), MAX(from_session_id) FROM handoffs WHERE project_id = ?1",
                rusqlite::params![&other.as_bytes()[..]],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            handoffs_in_other, 1,
            "the handoff row in the other project must survive"
        );
        assert!(
            from_session_id.is_none(),
            "the handoff's from_session_id must be nulled, not the row deleted"
        );
    }

    /// The cross-project profile keeps the user's own sentence from a prompt
    /// in `profile_candidates`, keyed `session:<id>`. Purging the session must
    /// take that evidence with it, including the candidate harvested from a
    /// prompt the session recorded in another project: the purge deletes that
    /// observation through the cascade, so its sentence must not outlive it.
    /// A sibling session's candidates (in both projects) and a page candidate
    /// are the controls.
    #[test]
    fn purge_session_deletes_the_profile_candidates_harvested_from_it() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let (purged, _) = seed_session(&mut conn, ws, proj, "target");
        let (sibling, _) = seed_session(&mut conn, ws, proj, "sibling");
        // A prompt the purged session recorded in `other` (follow-cwd routing).
        let mut stray = hook_observation(&hook_session(purged, ws, proj, None));
        stray.project_id = other;
        stray.body = "obs-in-other-project".into();
        insert_observation(&mut conn, &stray).unwrap();
        let candidate = |project: ProjectId, kind: &str, source_ref: String| {
            conn.execute(
                "INSERT INTO profile_candidates \
                 (workspace_id, project_id, source_kind, source_ref, topic_key, category, \
                  statement, quote, observed_at, generality) \
                 VALUES (?1, ?2, ?3, ?4, 'topic', 'workflow', 'statement', 'quote', 1, 'general')",
                params![ws.as_bytes(), project.as_bytes(), kind, source_ref],
            )
            .unwrap();
        };
        candidate(proj, "prompt", format!("session:{purged}"));
        candidate(proj, "prompt", format!("session:{sibling}"));
        candidate(proj, "page", "page:_rules/keep.md".into());
        candidate(other, "prompt", format!("session:{purged}"));
        candidate(other, "prompt", format!("session:{sibling}"));

        let summary = purge_session(
            &mut conn,
            ws,
            proj,
            purged,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        assert_eq!(summary.collateral_observations_deleted, 1);

        let remaining: Vec<(Vec<u8>, String)> = {
            let mut stmt = conn
                .prepare("SELECT project_id, source_ref FROM profile_candidates ORDER BY id")
                .unwrap();
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(
            remaining,
            [
                (proj.as_bytes().to_vec(), format!("session:{sibling}")),
                (proj.as_bytes().to_vec(), "page:_rules/keep.md".to_owned()),
                (other.as_bytes().to_vec(), format!("session:{sibling}")),
            ]
        );
    }

    /// A purge must be terminal. The events that produced a session can sit
    /// undelivered in a client hook spool for days (#493 measured spools with
    /// thousands), so without a tombstone the next drain recreates the session
    /// row and the observations land again — silently undoing a deletion an
    /// application already reported to its user.
    #[test]
    fn a_purged_session_is_not_recreated_by_late_arriving_events() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let (sid, _) = seed_session(&mut conn, ws, proj, "target");
        purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();

        // Exactly what a spool drain delivers after the purge.
        let session = hook_session(sid, ws, proj, None);
        let err =
            begin_session(&mut conn, &session).expect_err("a purged session must not be recreated");
        assert!(matches!(err, StoreError::SessionPurged(_)), "got {err:?}");

        assert_eq!(
            count(&conn, "SELECT COUNT(*) FROM sessions"),
            0,
            "still gone"
        );
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM observations"), 0);
    }

    /// `begin_session` is not the only way a hook event creates a session:
    /// live ingest goes through `admit_hook_session_event`, which inserts the
    /// row itself. The purge must hold against it as well (#387). A sibling
    /// session and the same id in another project are the controls.
    #[test]
    fn a_purged_session_is_not_recreated_by_hook_admission() {
        let admit = |conn: &mut Connection, session: &NewSession| {
            admit_hook_session_event(
                conn,
                session,
                &hook_observation(session),
                &OwnerFilter::Any,
                None,
                None,
                None,
            )
        };
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let (purged, _) = seed_session(&mut conn, ws, proj, "target");
        let (sibling, _) = seed_session(&mut conn, ws, proj, "sibling");
        purge_session(
            &mut conn,
            ws,
            proj,
            purged,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();

        let session = hook_session(purged, ws, proj, None);
        let err = admit(&mut conn, &session).expect_err("must stay purged");
        assert!(matches!(err, StoreError::SessionPurged(_)), "got {err:?}");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sessions"), 1);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM observations"), 1);

        let sibling_session = hook_session(sibling, ws, proj, None);
        let admitted = admit(&mut conn, &sibling_session).unwrap();
        assert!(matches!(admitted, HookSessionAdmission::Observation { .. }));

        let other = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let elsewhere = hook_session(purged, ws, other, None);
        let admitted = admit(&mut conn, &elsewhere).unwrap();
        assert!(matches!(admitted, HookSessionAdmission::Observation { .. }));
    }

    /// The tombstone is scoped: purging a session id in one project must not
    /// block ingest for the same id in another, or one purge could deny
    /// capture across the whole store.
    #[test]
    fn a_tombstone_does_not_block_the_same_session_id_in_another_project() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let (sid, _) = seed_session(&mut conn, ws, proj, "target");
        purge_session(
            &mut conn,
            ws,
            proj,
            sid,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();

        let elsewhere = hook_session(sid, ws, other, None);
        begin_session(&mut conn, &elsewhere)
            .expect("a purge in one project must not suppress ingest in another");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sessions"), 1);
    }

    fn session_end_observation(session: &NewSession) -> NewObservation {
        let mut observation = hook_observation(session);
        observation.kind = ObservationKind::SessionEnd;
        observation
    }

    fn seed_ingest_key(conn: &Connection, project_id: ProjectId, key: &str, completed: bool) {
        conn.execute(
            "INSERT INTO ingest_keys (project_id, key, seen_at, completed_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                project_id.as_bytes(),
                key,
                Timestamp::now().as_microsecond(),
                completed.then_some(Timestamp::now().as_microsecond()),
            ],
        )
        .unwrap();
    }

    fn admitted_session(admission: HookSessionAdmission) -> AdmittedSession {
        match admission {
            HookSessionAdmission::Observation { session, .. }
            | HookSessionAdmission::EndOpen { session, .. }
            | HookSessionAdmission::ReEnd { session, .. }
            | HookSessionAdmission::AlreadyEnded { session } => session,
            HookSessionAdmission::InvalidMissingEnd | HookSessionAdmission::InvalidScopedEnd => {
                panic!("expected admitted session")
            }
        }
    }

    fn page(
        ws: ai_memory_core::WorkspaceId,
        proj: ai_memory_core::ProjectId,
        path: &str,
        body: &str,
    ) -> NewPage {
        NewPage {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new(path).unwrap(),
            title: "test".into(),
            body: body.into(),
            tier: Tier::Semantic,
            frontmatter_json: serde_json::json!({}),
            pinned: false,
            links: Vec::new(),
            author_id: None,
            expires_at: None,
            entities: Vec::new(),
            evidence: Vec::new(),
            trust_class: None,
        }
    }

    #[test]
    fn conditional_page_batch_is_all_or_nothing() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let first_path = "notes/first.md";
        let second_path = "notes/second.md";
        let first_id = upsert_page(&mut conn, &page(ws, proj, first_path, "first-v1")).unwrap();
        let second_id = upsert_page(&mut conn, &page(ws, proj, second_path, "second-v1")).unwrap();
        let concurrent = upsert_page(&mut conn, &page(ws, proj, second_path, "second-v2")).unwrap();

        let stale = vec![
            (
                page(ws, proj, first_path, "first-stale-batch"),
                PagePrecondition::Latest(first_id),
            ),
            (
                page(ws, proj, second_path, "second-stale-batch"),
                PagePrecondition::Latest(second_id),
            ),
        ];
        assert_eq!(
            upsert_pages_batch_if(&mut conn, &stale).unwrap(),
            ConditionalBatchUpsert::Mismatch {
                index: 1,
                current: Some(concurrent),
            }
        );
        fn latest_body(conn: &Connection, ws: WorkspaceId, proj: ProjectId, path: &str) -> String {
            conn.query_row(
                "SELECT body FROM pages WHERE workspace_id = ?1 AND project_id = ?2 \
                 AND path = ?3 AND is_latest = 1",
                params![ws.as_bytes(), proj.as_bytes(), path],
                |row| row.get(0),
            )
            .unwrap()
        }
        assert_eq!(latest_body(&conn, ws, proj, first_path), "first-v1");
        assert_eq!(latest_body(&conn, ws, proj, second_path), "second-v2");

        let fresh = vec![
            (
                page(ws, proj, first_path, "first-v2"),
                PagePrecondition::Latest(first_id),
            ),
            (
                page(ws, proj, second_path, "second-v3"),
                PagePrecondition::Latest(concurrent),
            ),
        ];
        let ConditionalBatchUpsert::Upserted(ids) =
            upsert_pages_batch_if(&mut conn, &fresh).unwrap()
        else {
            panic!("current preconditions must admit the whole batch");
        };
        assert_eq!(ids.len(), 2);
        assert_eq!(latest_body(&conn, ws, proj, first_path), "first-v2");
        assert_eq!(latest_body(&conn, ws, proj, second_path), "second-v3");
    }

    /// The V65 A2 marker is derived from the `compacted: true` frontmatter
    /// mirror at the single write choke point, in the same transaction as the
    /// body — a normal write leaves it NULL, so every pre-A2 path is unchanged.
    #[test]
    fn upsert_derives_compacted_at_from_frontmatter_mirror() {
        let (_tmp, mut conn, ws, proj) = fresh_db();

        // A normal write has no `compacted` key → marker stays NULL.
        let plain = upsert_page(&mut conn, &page(ws, proj, "notes/plain.md", "body")).unwrap();
        let plain_marker: Option<i64> = conn
            .query_row(
                "SELECT compacted_at FROM pages WHERE id = ?1",
                rusqlite::params![plain.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(plain_marker, None, "an ordinary write is never marked");

        // A write carrying the frontmatter mirror sets the marker.
        let mut compacted = page(ws, proj, "notes/compacted.md", "residue");
        compacted.frontmatter_json = serde_json::json!({"compacted": true});
        let compacted_id = upsert_page(&mut conn, &compacted).unwrap();
        let marker: Option<i64> = conn
            .query_row(
                "SELECT compacted_at FROM pages WHERE id = ?1",
                rusqlite::params![compacted_id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(marker.is_some(), "the frontmatter mirror sets compacted_at");
    }

    /// A page written before entity extraction — tags in frontmatter but
    /// no entity links — is backfilled from those tags, with the link's
    /// window opening at the page version's creation. A page written with
    /// entities is left alone, and a re-run is a no-op.
    #[test]
    fn backfill_entity_index_populates_from_tags_idempotently() {
        let (_tmp, mut conn, ws, proj) = fresh_db();

        // Pre-fix page: tags present, but the write set no entities, so it
        // has no entity links — exactly what a mature store looks like.
        let mut stale = page(ws, proj, "concepts/writer.md", "the writer actor");
        stale.frontmatter_json = serde_json::json!({"tags": ["SQLite", "Concurrency"]});
        stale.entities = Vec::new();
        let stale_id = upsert_page(&mut conn, &stale).unwrap();
        let stale_created: i64 = conn
            .query_row(
                "SELECT created_at FROM pages WHERE id = ?1",
                params![stale_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();

        // Already-indexed page: written with entities through the normal
        // path. The backfill must not touch it.
        let mut indexed = page(ws, proj, "concepts/search.md", "fts and vectors");
        indexed.entities = vec!["fts5".into()];
        upsert_page(&mut conn, &indexed).unwrap();
        let links_before: i64 = conn
            .query_row("SELECT COUNT(*) FROM entity_page_links", [], |r| r.get(0))
            .unwrap();

        let summary = backfill_entity_index(&mut conn).unwrap();
        assert_eq!(summary.pages_backfilled, 1, "only the tag-only page");
        assert_eq!(summary.links_added, 2, "sqlite + concurrency");

        // Entities exist, normalized, and the links carry the page
        // version's own creation instant as the window open (docs/temporal).
        let names: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT e.name FROM entities e \
                     JOIN entity_page_links l ON l.entity_id = e.id \
                     WHERE l.page_id = ?1 ORDER BY e.name",
                )
                .unwrap();
            let rows = stmt
                .query_map(params![stale_id.as_bytes()], |r| r.get(0))
                .unwrap();
            rows.collect::<Result<_, _>>().unwrap()
        };
        assert_eq!(names, vec!["concurrency".to_string(), "sqlite".to_string()]);
        let valid_from: i64 = conn
            .query_row(
                "SELECT DISTINCT valid_from FROM entity_page_links WHERE page_id = ?1",
                params![stale_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            valid_from, stale_created,
            "window opens at the version's created_at"
        );

        // Idempotent: a second pass finds no candidates and inserts nothing.
        let again = backfill_entity_index(&mut conn).unwrap();
        assert_eq!(again, EntityBackfillSummary::default(), "re-run is a no-op");
        let links_after: i64 = conn
            .query_row("SELECT COUNT(*) FROM entity_page_links", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            links_after,
            links_before + 2,
            "the pre-existing entity page kept its single link; only the stale page gained two"
        );
    }

    /// The exact backfill the original V62 ran in-migration, kept here as
    /// the golden reference the chunked boot step must reproduce byte for
    /// byte. (The shipped V62 is now DDL-only; #776.)
    const ORIGINAL_V62_BACKFILL: &str = "\
        UPDATE pages SET valid_from = created_at; \
        UPDATE pages SET valid_to = ( \
            SELECT MIN(s.created_at) FROM pages s WHERE s.supersedes = pages.id \
        ) WHERE EXISTS (SELECT 1 FROM pages s WHERE s.supersedes = pages.id); \
        UPDATE pages SET valid_to = COALESCE( \
            superseded_at, \
            (SELECT MIN(l.superseded_at) FROM entity_page_links l WHERE l.page_id = pages.id), \
            updated_at) \
        WHERE is_latest = 0 AND valid_to IS NULL \
          AND NOT EXISTS (SELECT 1 FROM pages s WHERE s.supersedes = pages.id);";

    /// Seed a pre-backfill `pages` fixture (windows still NULL) exercising
    /// every branch of the two supersession rules: a three-version chain, a
    /// decay tombstone, a reorg retirement recorded only at link grain, an
    /// `updated_at`-fallback retirement, and a latest open version.
    fn seed_page_window_fixture(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE pages (
                 id INTEGER PRIMARY KEY, created_at INTEGER, updated_at INTEGER,
                 superseded_at INTEGER, supersedes INTEGER, is_latest INTEGER,
                 valid_from INTEGER, valid_to INTEGER);
             CREATE TABLE entity_page_links (page_id INTEGER, superseded_at INTEGER);
             INSERT INTO pages
                 (id, created_at, updated_at, superseded_at, supersedes, is_latest) VALUES
                 (1, 100, 100, NULL, NULL, 0),   -- chain v1, superseded by 2
                 (2, 200, 200, NULL, 1,    0),   -- chain v2, superseded by 3
                 (3, 300, 300, NULL, 2,    1),   -- chain v3, latest/open
                 (4, 100, 100, 450,  NULL, 0),   -- decay tombstone
                 (5, 100, 100, NULL, NULL, 0),   -- reorg: retired at link grain
                 (6, 100, 600, NULL, NULL, 0),   -- successor-less: updated_at fallback
                 (7, 100, 100, NULL, NULL, 1);   -- latest open, no successor
             INSERT INTO entity_page_links (page_id, superseded_at) VALUES (5, 500);",
        )
        .unwrap();
    }

    fn read_windows(conn: &Connection) -> Vec<(i64, Option<i64>, Option<i64>)> {
        conn.prepare("SELECT id, valid_from, valid_to FROM pages ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Golden equivalence: the chunked boot backfill produces exactly the
    /// windows the original single-transaction V62 SQL produced.
    #[test]
    fn page_window_backfill_matches_original_v62_sql() {
        let reference = Connection::open_in_memory().unwrap();
        seed_page_window_fixture(&reference);
        reference.execute_batch(ORIGINAL_V62_BACKFILL).unwrap();
        let expected = read_windows(&reference);

        let mut chunked = Connection::open_in_memory().unwrap();
        seed_page_window_fixture(&chunked);
        // A tiny batch forces several batches over the seven-row fixture.
        let summary = backfill_page_windows_in_batches(&mut chunked, 2).unwrap();
        assert_eq!(summary.pages_backfilled, 7);
        assert!(summary.batches >= 4, "batch=2 over 7 rows: {summary:?}");

        assert_eq!(read_windows(&chunked), expected);
        // Spell out the intent so a rule regression is legible, not just a diff.
        assert_eq!(
            expected,
            vec![
                (1, Some(100), Some(200)), // closed at successor v2's birth
                (2, Some(200), Some(300)), // closed at successor v3's birth
                (3, Some(300), None),      // latest stays open
                (4, Some(100), Some(450)), // decay marker wins
                (5, Some(100), Some(500)), // link-grain retirement
                (6, Some(100), Some(600)), // updated_at fallback
                (7, Some(100), None),      // latest open, no successor
            ],
        );
    }

    /// Idempotency / resume: an interrupted run (some rows committed, the
    /// rest still NULL) resumes from the cursor, does no double work, and
    /// converges to the correct final state.
    #[test]
    fn page_window_backfill_resumes_after_interruption() {
        let reference = Connection::open_in_memory().unwrap();
        seed_page_window_fixture(&reference);
        reference.execute_batch(ORIGINAL_V62_BACKFILL).unwrap();
        let expected = read_windows(&reference);

        let mut conn = Connection::open_in_memory().unwrap();
        seed_page_window_fixture(&conn);
        // Simulate a prior run that committed the windows for a subset before
        // being interrupted: copy the correct values for ids 1..=3 only.
        for (id, from, to) in expected.iter().filter(|(id, _, _)| *id <= 3) {
            conn.execute(
                "UPDATE pages SET valid_from = ?2, valid_to = ?3 WHERE id = ?1",
                params![id, from, to],
            )
            .unwrap();
        }

        // Resume: only the four still-NULL rows are touched — no double work.
        let summary = backfill_page_windows_in_batches(&mut conn, 2).unwrap();
        assert_eq!(
            summary.pages_backfilled, 4,
            "resume skips the already-committed rows: {summary:?}"
        );
        assert_eq!(read_windows(&conn), expected, "final state converges");

        // Running once more is a pure no-op (cursor is empty).
        let again = backfill_page_windows(&mut conn).unwrap();
        assert_eq!(again, PageWindowBackfillSummary::default());
        assert_eq!(read_windows(&conn), expected);
    }

    /// Inert on an already-migrated store: every page written through the
    /// live path already has its window, so the boot step finds no candidate
    /// and returns immediately without writing.
    #[test]
    fn page_window_backfill_is_inert_on_migrated_store() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        for body in ["one", "two"] {
            upsert_page(&mut conn, &page(ws, proj, "notes/x.md", body)).unwrap();
        }
        // The live write path stamps valid_from on every version.
        let nulls: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages WHERE valid_from IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(nulls, 0, "write path already populated the windows");

        let read = |conn: &Connection| -> Vec<(Option<i64>, Option<i64>)> {
            conn.prepare("SELECT valid_from, valid_to FROM pages ORDER BY created_at, valid_from")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        let before = read(&conn);
        let summary = backfill_page_windows(&mut conn).unwrap();
        assert_eq!(
            summary,
            PageWindowBackfillSummary::default(),
            "no candidates: fast no-op with no writes"
        );
        assert_eq!(read(&conn), before, "state untouched");
    }

    /// WAL-bound: with a checkpoint after every batch, the `-wal` file stays
    /// a small multiple of one batch's writes rather than growing with the
    /// row count — the whole point of the reshape (#776).
    #[test]
    fn page_window_backfill_keeps_wal_bounded() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("wal.sqlite");
        let mut conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch(
            "CREATE TABLE pages (
                 id INTEGER PRIMARY KEY, created_at INTEGER, updated_at INTEGER,
                 superseded_at INTEGER, supersedes INTEGER, is_latest INTEGER,
                 valid_from INTEGER, valid_to INTEGER);
             CREATE TABLE entity_page_links (page_id INTEGER, superseded_at INTEGER);",
        )
        .unwrap();
        {
            let tx = conn.transaction().unwrap();
            for id in 1..=2_000 {
                tx.execute(
                    "INSERT INTO pages (id, created_at, updated_at, is_latest) \
                     VALUES (?1, 100, 100, 1)",
                    params![id],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();

        let batch = 50;
        let summary = backfill_page_windows_in_batches(&mut conn, batch).unwrap();
        assert_eq!(summary.pages_backfilled, 2_000);
        assert_eq!(summary.batches, 40, "2000 rows / batch of 50");

        // The per-batch TRUNCATE keeps the log near-empty; it must not have
        // grown to hold all 2000 updates as one un-checkpointed transaction.
        let wal_len = std::fs::metadata(db_path.with_extension("sqlite-wal"))
            .map(|m| m.len())
            .unwrap_or(0);
        assert!(
            wal_len < 256 * 1024,
            "WAL not bounded by the between-batch checkpoint: {wal_len} bytes"
        );
    }

    /// Two bare source tables under the V87 derived indexes and triggers,
    /// holding `rows` pages and as many observations with no derived row yet:
    /// the shape of a store opened for the first time after that upgrade.
    fn unindexed_cjk_fixture(rows: i64) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE pages (title TEXT, body TEXT, path_search TEXT);
             CREATE TABLE observations (title TEXT, body TEXT);",
        )
        .unwrap();
        conn.execute_batch(include_str!("../migrations/V87__cjk_search_indexes.sql"))
            .unwrap();
        for i in 0..rows {
            conn.execute(
                "INSERT INTO pages (title, body, path_search) VALUES (?1, ?2, 'notes')",
                params![format!("page {i}"), format!("支付服务 {i}")],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO observations (title, body) VALUES ('prompt', ?1)",
                [format!("需要恢复索引 {i}")],
            )
            .unwrap();
        }
        conn
    }

    /// Source rows still without a derived row, as `(pages, observations)`.
    fn missing_cjk_rows(conn: &Connection) -> (i64, i64) {
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        (
            count(
                "SELECT COUNT(*) FROM pages p \
                 WHERE NOT EXISTS (SELECT 1 FROM pages_cjk_fts f WHERE f.rowid = p.rowid)",
            ),
            count(
                "SELECT COUNT(*) FROM observations o \
                 WHERE NOT EXISTS (SELECT 1 FROM observations_cjk_fts f WHERE f.rowid = o.rowid)",
            ),
        )
    }

    /// The cursor must pick up a missing row that follows an indexed one
    /// inside a batch window, stop after the last one, and leave a repaired
    /// store alone on the next run.
    #[test]
    fn cjk_backfill_resumes_past_indexed_rows_in_small_batches() {
        let mut conn = unindexed_cjk_fixture(7);
        // What an interrupted earlier run leaves behind: a prefix, a row in
        // the middle and the last row already carry their derived rows.
        for rowid in [1, 2, 4, 7] {
            conn.execute(
                "INSERT INTO pages_cjk_fts (rowid, title, body, path_search) \
                 VALUES (?1, '', '', '')",
                [rowid],
            )
            .unwrap();
        }
        for rowid in [3, 6] {
            conn.execute(
                "INSERT INTO observations_cjk_fts (rowid, title, body) VALUES (?1, '', '')",
                [rowid],
            )
            .unwrap();
        }
        assert_eq!(missing_cjk_rows(&conn), (3, 5));

        let summary = backfill_cjk_indexes_in_batches(&mut conn, 2).unwrap();
        assert_eq!((summary.pages, summary.observations), (3, 5));
        assert_eq!(missing_cjk_rows(&conn), (0, 0));
        // The repaired rows carry their terms, not placeholders.
        let searchable: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages_cjk_fts WHERE pages_cjk_fts MATCH 'body:支付'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(searchable, 3);

        let again = backfill_cjk_indexes(&mut conn).unwrap();
        assert_eq!(again, CjkBackfillSummary::default());
    }

    /// The cursor starts at the smallest rowid SQLite can store, so a row
    /// there (and one at the other end) is repaired like any other.
    #[test]
    fn cjk_backfill_covers_the_extreme_rowids() {
        let mut conn = unindexed_cjk_fixture(0);
        for rowid in [i64::MIN, i64::MAX] {
            conn.execute(
                "INSERT INTO pages (rowid, title, body, path_search) \
                 VALUES (?1, 'edge', '支付服务', 'notes')",
                [rowid],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO observations (rowid, title, body) \
                 VALUES (?1, 'prompt', '需要恢复索引')",
                [rowid],
            )
            .unwrap();
        }
        assert_eq!(missing_cjk_rows(&conn), (2, 2));

        let summary = backfill_cjk_indexes_in_batches(&mut conn, 1).unwrap();
        assert_eq!((summary.pages, summary.observations), (2, 2));
        assert_eq!(missing_cjk_rows(&conn), (0, 0));
        assert_eq!(
            backfill_cjk_indexes(&mut conn).unwrap(),
            CjkBackfillSummary::default()
        );
    }

    /// Doubling the rows must not quadruple the work. Each batch resumes
    /// after the last rowid it indexed instead of probing the indexed prefix
    /// again, which made the pass quadratic on a large upgraded store (#1652).
    /// SQLite's progress handler counts virtual-machine steps: a measure of
    /// the rows visited that, unlike a clock, reads the same on every machine.
    #[test]
    fn cjk_backfill_work_grows_linearly_with_the_row_count() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let steps = |rows: i64| -> usize {
            let mut conn = unindexed_cjk_fixture(rows);
            let visits = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&visits);
            conn.progress_handler(
                1,
                Some(move || {
                    counter.fetch_add(1, Ordering::Relaxed);
                    false
                }),
            )
            .unwrap();
            let summary = backfill_cjk_indexes_in_batches(&mut conn, 1).unwrap();
            assert_eq!(
                (summary.pages, summary.observations),
                (rows as u64, rows as u64)
            );
            visits.load(Ordering::Relaxed)
        };

        let small = steps(100);
        let large = steps(200);
        assert!(
            large < small * 3,
            "doubling the rows must not triple the work: {small} steps for 100, {large} for 200"
        );
    }

    #[test]
    fn cjk_and_entity_backfill_watermarks_skip_already_scanned_rows() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut conn = unindexed_cjk_fixture(200);
        conn.execute_batch(
            "CREATE TABLE backfill_watermarks (
                name TEXT PRIMARY KEY,
                max_rowid INTEGER NOT NULL
            ) WITHOUT ROWID;",
        )
        .unwrap();

        let first = backfill_cjk_indexes_in_batches(&mut conn, 50).unwrap();
        assert_eq!((first.pages, first.observations), (200, 200));

        let visits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&visits);
        conn.progress_handler(
            1,
            Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();

        let second = backfill_cjk_indexes_in_batches(&mut conn, 50).unwrap();
        assert_eq!(second, CjkBackfillSummary::default());
        let idle_steps = visits.load(Ordering::Relaxed);
        assert!(
            idle_steps < 1000,
            "second CJK backfill with watermark must be O(1), took {idle_steps} VM steps"
        );

        // Inserting a new row above the watermark must still be indexed.
        conn.progress_handler(1, None::<fn() -> bool>).unwrap();
        conn.execute(
            "INSERT INTO observations (rowid, title, body) VALUES (201, 'new', '支付新词')",
            [],
        )
        .unwrap();
        let third = backfill_cjk_indexes_in_batches(&mut conn, 50).unwrap();
        assert_eq!((third.pages, third.observations), (0, 1));
    }

    /// A checkpoint a reader holds back must not fail the operation it follows:
    /// the `VACUUM` has already committed. It is logged with the
    /// `(busy, log, checkpointed)` triple, left for a later checkpoint, and
    /// converges once the reader is gone.
    ///
    /// The test zeroes `busy_timeout` (rusqlite defaults to 5s) so the blocked
    /// checkpoint returns at once; the server's writer connection waits up to
    /// its own 5s timeout for the reader first.
    #[test]
    fn compact_survives_a_checkpoint_blocked_by_an_open_reader() {
        let (tmp, mut conn, ..) = fresh_db();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.pragma_update(None, "busy_timeout", 0).unwrap();
        conn.execute_batch(
            "CREATE TABLE junk (b BLOB);
             INSERT INTO junk VALUES (zeroblob(500000));
             INSERT INTO junk VALUES (zeroblob(500000));
             DELETE FROM junk;",
        )
        .unwrap();
        let wal = tmp.path().join("test.sqlite-wal");

        // A read transaction pins a snapshot older than the VACUUM's frames.
        let reader = Connection::open(tmp.path().join("test.sqlite")).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM junk;")
            .unwrap();

        let mut summary = None;
        let logs = capture_warnings(|| summary = Some(compact(&mut conn)));
        summary
            .unwrap()
            .expect("a blocked checkpoint must not fail the VACUUM that preceded it");
        // The subscriber colours field names; drop the escape sequences so
        // the `busy=1` below reads as plain text.
        let mut plain = String::new();
        let mut chars = logs.chars();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                chars.by_ref().find(|c| *c == 'm');
            } else {
                plain.push(c);
            }
        }
        assert!(
            plain.contains("blocked by an active reader")
                && plain.contains("busy=1")
                && plain.contains("log=")
                && plain.contains("checkpointed="),
            "the blocked checkpoint is logged with its triple: {plain:?}"
        );
        assert!(
            std::fs::metadata(&wal).unwrap().len() > 0,
            "control: the reader really did hold the checkpoint back"
        );

        // Convergence, no retry loop needed: the next checkpoint finishes.
        reader.execute_batch("COMMIT;").unwrap();
        let triple = wal_checkpoint_truncate(&conn).unwrap();
        assert_eq!(triple.busy, 0);
        assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);
    }

    /// Control for the warning above: an unblocked checkpoint is silent, so a
    /// log line means a reader really did hold it back.
    #[test]
    fn compact_truncates_the_wal_without_warning_when_no_reader_is_open() {
        let (tmp, mut conn, ..) = fresh_db();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch(
            "CREATE TABLE junk (b BLOB);
             INSERT INTO junk VALUES (zeroblob(500000));
             DELETE FROM junk;",
        )
        .unwrap();

        let mut summary = None;
        let logs = capture_warnings(|| summary = Some(compact(&mut conn)));
        summary.unwrap().unwrap();

        assert!(!logs.contains("checkpoint"), "unexpected warning: {logs:?}");
        let wal = tmp.path().join("test.sqlite-wal");
        assert_eq!(std::fs::metadata(wal).map_or(0, |m| m.len()), 0);
    }

    #[test]
    fn page_feedback_is_scoped_rebuildable_and_audited() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let path = PagePath::new("notes/shared.md").unwrap();
        let target_id = upsert_page(&mut conn, &page(ws, proj, path.as_str(), "target")).unwrap();
        upsert_page(&mut conn, &page(ws, other, path.as_str(), "other")).unwrap();

        let author = UserId::new();
        let now = Timestamp::now().as_microsecond();
        conn.execute(
            "INSERT INTO users (id, username, created_at) \
             VALUES (?1, 'feedback-author', ?2)",
            params![author.as_bytes(), now],
        )
        .unwrap();
        let params = crate::decay::DecayParams::default();

        let first = record_page_feedback(
            &mut conn,
            ws,
            proj,
            &path,
            FeedbackKind::Helpful,
            Some("useful"),
            Some(author),
            &params,
        )
        .unwrap()
        .unwrap();
        assert_eq!(first.0, target_id);
        assert!((first.1 - 1.25).abs() < f64::EPSILON);

        let second = record_page_feedback(
            &mut conn,
            ws,
            proj,
            &path,
            FeedbackKind::NotHelpful,
            None,
            Some(author),
            &params,
        )
        .unwrap()
        .unwrap();
        assert_eq!(second.0, target_id);
        assert!((second.1 - 1.0).abs() < f64::EPSILON);

        let target_salience: Option<f64> = conn
            .query_row(
                "SELECT salience FROM pages WHERE id = ?1",
                params![target_id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(target_salience, Some(1.0));
        let other_salience: Option<f64> = conn
            .query_row(
                "SELECT salience FROM pages \
                 WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND is_latest = 1",
                params![ws.as_bytes(), other.as_bytes(), path.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            other_salience, None,
            "same path in another scope must not move"
        );

        let events: Vec<(String, Option<String>, f64, Vec<u8>)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT kind, reason, salience_after, author_id FROM page_feedback \
                     WHERE page_id = ?1 ORDER BY rowid ASC",
                )
                .unwrap();
            stmt.query_map(params![target_id.as_bytes()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        };
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].0, "helpful");
        assert_eq!(events[0].1.as_deref(), Some("useful"));
        assert_eq!(events[0].2, 1.25);
        assert_eq!(events[1].0, "not_helpful");
        assert_eq!(events[1].2, 1.0);
        assert!(events.iter().all(|event| event.3 == author.as_bytes()[..]));

        let audit_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM audit_log \
                 WHERE op = 'page_feedback' AND page_id = ?1 AND author_id = ?2",
                params![target_id.as_bytes(), author.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(audit_rows, 2);
    }

    #[test]
    fn page_feedback_noop_and_failure_leave_no_partial_state() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let params = crate::decay::DecayParams::default();
        let missing = PagePath::new("notes/missing.md").unwrap();
        assert!(
            record_page_feedback(
                &mut conn,
                ws,
                proj,
                &missing,
                FeedbackKind::Helpful,
                None,
                None,
                &params,
            )
            .unwrap()
            .is_none()
        );

        let path = PagePath::new("notes/rollback.md").unwrap();
        let page_id = upsert_page(&mut conn, &page(ws, proj, path.as_str(), "body")).unwrap();
        let err = record_page_feedback(
            &mut conn,
            ws,
            proj,
            &path,
            FeedbackKind::Wrong,
            Some("must roll back"),
            Some(UserId::new()),
            &params,
        )
        .expect_err("unknown author must violate the feedback FK");
        assert!(
            matches!(err, StoreError::Sqlite(_)),
            "unexpected error: {err}"
        );

        let (feedback_rows, audit_rows, salience): (i64, i64, Option<f64>) = conn
            .query_row(
                "SELECT \
                    (SELECT COUNT(*) FROM page_feedback), \
                    (SELECT COUNT(*) FROM audit_log WHERE op = 'page_feedback'), \
                    (SELECT salience FROM pages WHERE id = ?1)",
                params![page_id.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(feedback_rows, 0);
        assert_eq!(audit_rows, 0);
        assert_eq!(salience, None);
    }

    #[test]
    fn rewriting_a_flagged_page_retires_the_flag_but_keeps_its_event() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let path = PagePath::new("notes/versioned.md").unwrap();
        let old_id = upsert_page(&mut conn, &page(ws, proj, path.as_str(), "old")).unwrap();
        let params = crate::decay::DecayParams::default();
        record_page_feedback(
            &mut conn,
            ws,
            proj,
            &path,
            FeedbackKind::Stale,
            Some("outdated"),
            None,
            &params,
        )
        .unwrap()
        .unwrap();

        let new_id = upsert_page(&mut conn, &page(ws, proj, path.as_str(), "new")).unwrap();
        assert_ne!(old_id, new_id);
        let new_salience: Option<f64> = conn
            .query_row(
                "SELECT salience FROM pages WHERE id = ?1",
                params![new_id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(new_salience, None);

        let (events, open_flags): (i64, i64) = conn
            .query_row(
                "SELECT \
                    (SELECT COUNT(*) FROM page_feedback WHERE page_id = ?1), \
                    (SELECT COUNT(*) FROM page_feedback f \
                     JOIN pages pg ON pg.id = f.page_id AND pg.is_latest = 1 \
                     WHERE f.page_id = ?1)",
                params![old_id.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(events, 1, "supersession keeps the append-only event");
        assert_eq!(open_flags, 0, "superseded feedback must not remain open");
    }

    /// Trickier path: upserting a page with a CHANGED body must
    /// produce a NEW row and mark the previous row `is_latest = 0`.
    /// This is the M7 supersession chain — the entire wiki versioning
    /// guarantee rides on it.
    /// V16: every page write lands an `audit_log` row whose
    /// `author_id` mirrors the NewPage's. Anonymous writes leave it
    /// NULL (the entire audit-log-by-author query pattern relies on
    /// the partial index covering only the non-NULL minority).
    #[test]
    fn audit_log_records_author_for_attributed_create_page() {
        use ai_memory_core::UserId;

        let (_tmp, mut conn, ws, proj) = fresh_db();

        // Seed a synthetic user row so the FK on author_id resolves.
        let user_id = UserId::new();
        let now = jiff::Timestamp::now().as_microsecond();
        conn.execute(
            "INSERT INTO users (id, username, name, email, created_at) \
             VALUES (?1, 'alice', NULL, NULL, ?2)",
            params![user_id.as_bytes(), now],
        )
        .unwrap();

        let mut np = page(ws, proj, "notes/by-alice.md", "alice body");
        np.author_id = Some(user_id);
        let page_id = upsert_page(&mut conn, &np).unwrap();

        let author_bytes: Vec<u8> = conn
            .query_row(
                "SELECT author_id FROM audit_log \
                 WHERE op = 'create_page' AND page_id = ?1",
                params![page_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        let recorded = UserId::from_slice(&author_bytes).unwrap();
        assert_eq!(
            recorded, user_id,
            "create_page audit row must carry the writer's user_id"
        );
    }

    /// Backward-compat gate (and the headline of the "no behaviour
    /// change for legacy installs" promise): anonymous writes leave
    /// audit_log.author_id NULL — the partial index stays empty for
    /// pre-multi-user history.
    #[test]
    fn audit_log_records_null_author_for_anonymous_create_page() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let np = page(ws, proj, "notes/anon.md", "anon body");
        assert!(np.author_id.is_none());
        let page_id = upsert_page(&mut conn, &np).unwrap();

        let author: Option<Vec<u8>> = conn
            .query_row(
                "SELECT author_id FROM audit_log \
                 WHERE op = 'create_page' AND page_id = ?1",
                params![page_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            author.is_none(),
            "anonymous writes must record audit_log.author_id = NULL"
        );
    }

    /// Supersession rows carry the SUPERSEDING author, not the
    /// original. Two consecutive attributed writes (alice then bob)
    /// yield a create_page row tagged alice and a supersede_page row
    /// tagged bob — point-in-time truth, not "latest author".
    #[test]
    fn audit_log_supersede_records_new_authors_identity() {
        use ai_memory_core::UserId;

        let (_tmp, mut conn, ws, proj) = fresh_db();
        let now = jiff::Timestamp::now().as_microsecond();
        let alice = UserId::new();
        let bob = UserId::new();
        conn.execute(
            "INSERT INTO users (id, username, name, email, created_at) \
             VALUES (?1, 'alice', NULL, NULL, ?2), \
                    (?3, 'bob',   NULL, NULL, ?2)",
            params![alice.as_bytes(), now, bob.as_bytes()],
        )
        .unwrap();

        let mut np1 = page(ws, proj, "notes/shared.md", "v1");
        np1.author_id = Some(alice);
        upsert_page(&mut conn, &np1).unwrap();

        let mut np2 = page(ws, proj, "notes/shared.md", "v2 — different body");
        np2.author_id = Some(bob);
        let v2_id = upsert_page(&mut conn, &np2).unwrap();

        let bob_bytes: Vec<u8> = conn
            .query_row(
                "SELECT author_id FROM audit_log \
                 WHERE op = 'supersede_page' AND page_id = ?1",
                params![v2_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            UserId::from_slice(&bob_bytes).unwrap(),
            bob,
            "supersede_page audit row must carry the SUPERSEDING author"
        );
    }

    #[test]
    fn upsert_page_supersedes_on_body_change() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let id1 = upsert_page(&mut conn, &page(ws, proj, "notes/foo.md", "v1 body")).unwrap();
        let id2 = upsert_page(&mut conn, &page(ws, proj, "notes/foo.md", "v2 body")).unwrap();

        assert_ne!(id1, id2, "supersession must produce a new row id");

        let latest_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages WHERE path = ?1 AND is_latest = 1",
                params!["notes/foo.md"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(latest_count, 1, "exactly one latest version expected");

        let total: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages WHERE path = ?1",
                params!["notes/foo.md"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(total, 2, "old version must remain on disk for history");

        // The newest row should point at the older as its predecessor
        // (supersedes column), so chains are reconstructible.
        let supersedes: Option<Vec<u8>> = conn
            .query_row(
                "SELECT supersedes FROM pages WHERE id = ?1",
                params![&id2.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert!(supersedes.is_some(), "new row must link to its predecessor");
    }

    /// B1 (#929 review): a page whose file disappears, gets reconcile-
    /// tombstoned, and then reappears must NOT start a brand-new,
    /// disconnected chain. Before this fix `upsert_page_in_tx`'s "no
    /// existing `is_latest = 1` row" branch always inserted with
    /// `supersedes = NULL`, leaving the tombstoned chain an orphan that
    /// `hard_delete_decayed_page_chain` would permanently destroy once
    /// `hard_delete_after_days` passed — even though the "deletion" was a
    /// false positive that had already self-healed. Exercises the exact
    /// mechanism end to end: tombstone -> file returns (a fresh
    /// `upsert_page`) -> hard-delete sweep with a cutoff equivalent to
    /// `hard_delete_after_days = 0` -> the prior (tombstoned) version must
    /// still exist and be reachable via the chain.
    #[test]
    fn reconcile_tombstone_resurrects_instead_of_orphaning_on_recreate() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let path = PagePath::new("concepts/flaky.md").unwrap();
        let original_id =
            upsert_page(&mut conn, &page(ws, proj, path.as_str(), "v1 body")).unwrap();

        // The file vanishes and the watcher's reconcile-delete safety net
        // tombstones it (mirrors `Wiki::tombstone_missing_page_if_latest`).
        assert!(
            soft_delete_for_reconcile_if_latest(&mut conn, ws, proj, &path, original_id).unwrap(),
            "precondition: the tombstone must take"
        );
        let tombstoned_superseded_at: Option<i64> = conn
            .query_row(
                "SELECT superseded_at FROM pages WHERE id = ?1",
                params![original_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            tombstoned_superseded_at.is_some(),
            "precondition: the tombstone sets superseded_at"
        );

        // The false positive self-heals: the file comes back and gets
        // reindexed, which is a fresh `upsert_page` call at the same path.
        let resurrected_id = upsert_page(
            &mut conn,
            &page(ws, proj, path.as_str(), "v1 body, but back"),
        )
        .unwrap();
        assert_ne!(original_id, resurrected_id);

        // The new version must re-link onto the tombstoned chain...
        let supersedes: Option<Vec<u8>> = conn
            .query_row(
                "SELECT supersedes FROM pages WHERE id = ?1",
                params![resurrected_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            supersedes.as_deref(),
            Some(&original_id.as_bytes()[..]),
            "the resurrected version must supersede the tombstoned chain, not start fresh"
        );
        // ...and the old row must no longer look like an eligible tombstone:
        // clearing `superseded_at` is what actually protects it, since
        // `hard_delete_decayed_page_chain`'s root query does not care who
        // points at a row via `supersedes`, only whether that row itself
        // still has `superseded_at IS NOT NULL`.
        let cleared_superseded_at: Option<i64> = conn
            .query_row(
                "SELECT superseded_at FROM pages WHERE id = ?1",
                params![original_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            cleared_superseded_at, None,
            "resurrection must clear the old row's superseded_at"
        );

        // Simulate the forget sweep's hard-delete pass with
        // `hard_delete_after_days = 0` (an immediate cutoff: `now`).
        let cutoff_now = jiff::Timestamp::now().as_microsecond();
        let candidates = {
            let mut stmt = conn
                .prepare(
                    "SELECT id FROM pages WHERE workspace_id = ?1 AND project_id = ?2 \
                     AND path = ?3 AND is_latest = 0 AND superseded_at IS NOT NULL \
                     AND superseded_at <= ?4",
                )
                .unwrap();
            let rows = stmt
                .query_map(
                    params![ws.as_bytes(), proj.as_bytes(), path.as_str(), cutoff_now],
                    |r| r.get::<_, Vec<u8>>(0),
                )
                .unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert!(
            candidates.is_empty(),
            "a resurrected chain's old version must not even be a hard-delete candidate: {candidates:?}"
        );
        let deleted = hard_delete_decayed_page_chain(
            &mut conn,
            ws,
            proj,
            &path,
            original_id,
            Some(resurrected_id),
            cutoff_now,
        )
        .unwrap();
        assert_eq!(
            deleted, 0,
            "the sweep must refuse to delete a chain member that is no longer a tombstone root"
        );

        // The prior version is still there and reachable via the chain.
        let still_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages WHERE id = ?1",
                params![original_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(still_exists, 1, "the tombstoned version must survive");
        let reachable_via_chain: Vec<u8> = conn
            .query_row(
                "SELECT supersedes FROM pages WHERE id = ?1",
                params![resurrected_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reachable_via_chain, original_id.as_bytes());
    }

    /// Idempotency: re-upserting the same body should NOT create a
    /// second row. The watcher's reconciliation calls upsert_page on
    /// every file on every tick — without this, a quiet repo would
    /// accumulate spurious history every 30 seconds.
    #[test]
    fn upsert_page_is_noop_when_body_unchanged() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let p = page(ws, proj, "notes/foo.md", "same body");
        let id1 = upsert_page(&mut conn, &p).unwrap();
        let id2 = upsert_page(&mut conn, &p).unwrap();

        assert_eq!(id1, id2, "identical body should not supersede");
        conn.execute(
            "UPDATE pages SET updated_at = 123 WHERE id = ?1",
            params![id1.as_bytes()],
        )
        .unwrap();
        let id3 = upsert_page(&mut conn, &p).unwrap();
        assert_eq!(id1, id3, "identical body should keep the same page id");
        let updated_at: i64 = conn
            .query_row(
                "SELECT updated_at FROM pages WHERE id = ?1",
                params![id1.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            updated_at, 123,
            "unchanged content should not dirty the row"
        );
        let total: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages WHERE path = ?1",
                params!["notes/foo.md"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(total, 1, "no duplicate row for unchanged content");
    }

    fn evidence_count(conn: &Connection, page_id: &PageId) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM page_evidence WHERE page_id = ?1",
            params![page_id.as_bytes()],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// P2 (docs/design-hindsight-borrowings.md §3): a page write's cited
    /// evidence accrues in-transaction with the upsert. Reconsolidating the
    /// same (unchanged) content from a different session still hits the
    /// content short-circuit — same page id, no new version — but the new
    /// session's citation lands, and the SAME session citing it again is a
    /// no-op (`INSERT OR IGNORE` on the `(page_id, source_kind, source_id)`
    /// PK), never inflating the count.
    #[test]
    fn reconsolidating_the_same_page_accrues_evidence_per_distinct_session() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let mut p = page(ws, proj, "notes/foo.md", "same body");
        p.evidence = vec![PageEvidence {
            kind: PageEvidenceKind::Session,
            source_id: "session-a".into(),
            observations: Default::default(),
        }];
        let id = upsert_page(&mut conn, &p).unwrap();
        assert_eq!(evidence_count(&conn, &id), 1);

        p.evidence = vec![PageEvidence {
            kind: PageEvidenceKind::Session,
            source_id: "session-b".into(),
            observations: Default::default(),
        }];
        let id2 = upsert_page(&mut conn, &p).unwrap();
        assert_eq!(id2, id, "unchanged content must not create a new version");
        assert_eq!(evidence_count(&conn, &id), 2);

        let id3 = upsert_page(&mut conn, &p).unwrap();
        assert_eq!(id3, id);
        assert_eq!(
            evidence_count(&conn, &id),
            2,
            "re-citing the same session is a no-op"
        );
    }

    /// A page written with no evidence stays at count 0 ("unknown"), and a
    /// version created by a real content change (not the idempotent
    /// short-circuit) starts its own, separate evidence trail.
    #[test]
    fn upsert_page_with_no_evidence_stays_at_zero_and_new_versions_start_fresh() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let id1 = upsert_page(&mut conn, &page(ws, proj, "notes/foo.md", "v1 body")).unwrap();
        assert_eq!(evidence_count(&conn, &id1), 0);

        let mut p2 = page(ws, proj, "notes/foo.md", "v2 body");
        p2.evidence = vec![PageEvidence {
            kind: PageEvidenceKind::Session,
            source_id: "session-a".into(),
            observations: Default::default(),
        }];
        let id2 = upsert_page(&mut conn, &p2).unwrap();
        assert_ne!(id2, id1, "changed body supersedes to a new version");
        assert_eq!(
            evidence_count(&conn, &id1),
            0,
            "the old version is untouched"
        );
        assert_eq!(evidence_count(&conn, &id2), 1);
    }

    /// Purging a page must take its evidence with it (`ON DELETE CASCADE`,
    /// V63) — evidence never outlives the page version it supports.
    #[test]
    fn deleting_a_page_cascades_its_evidence_rows() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let mut p = page(ws, proj, "notes/foo.md", "body");
        p.evidence = vec![PageEvidence {
            kind: PageEvidenceKind::Session,
            source_id: "session-a".into(),
            observations: Default::default(),
        }];
        let id = upsert_page(&mut conn, &p).unwrap();
        assert_eq!(evidence_count(&conn, &id), 1);

        delete_page(
            &mut conn,
            ws,
            proj,
            &PagePath::new("notes/foo.md").unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(
            evidence_count(&conn, &id),
            0,
            "ON DELETE CASCADE must drop evidence with the page"
        );
    }

    /// OKF conformance happens at this choke point for every writer
    /// (docs/okf.md): a page stored with bare frontmatter comes back
    /// with the required `type`, a `generated {by, at}` stanza, and
    /// provenance derived from the session stamp. Breaking the
    /// conform call fails this test.
    #[test]
    fn stored_pages_are_okf_conformant() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let mut p = page(ws, proj, "gotchas/build.md", "watch out");
        p.frontmatter_json = serde_json::json!({
            "title": "Build gotcha",
            "session_id": "0192aaaa-0000-7000-8000-000000000000",
            "agent": "claude-code",
        });
        let id = upsert_page(&mut conn, &p).unwrap();
        let fm: String = conn
            .query_row(
                "SELECT frontmatter_json FROM pages WHERE id = ?1",
                params![id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        let fm: serde_json::Value = serde_json::from_str(&fm).unwrap();
        assert_eq!(fm["type"], "Gotcha");
        assert!(
            fm["generated"]["by"]
                .as_str()
                .unwrap()
                .starts_with("process:ai-memory/")
        );
        assert!(
            fm["generated"]["at"].as_str().unwrap().ends_with('Z'),
            "generated.at stamped on the new version"
        );
        assert_eq!(
            fm["sources"][0]["resource"],
            "ai-memory://session/0192aaaa-0000-7000-8000-000000000000"
        );
        // producer keys survive as extensions
        assert_eq!(fm["agent"], "claude-code");
    }

    /// The critical interaction: conformance adds `generated.at`, which
    /// differs per write — an unchanged page must STILL be a noop, or
    /// every rewrite would supersede itself over a timestamp.
    #[test]
    fn conformance_does_not_break_idempotent_rewrites() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let mut p = page(ws, proj, "notes/idem.md", "stable body");
        p.frontmatter_json = serde_json::json!({"title": "Idem"});
        let id1 = upsert_page(&mut conn, &p).unwrap();
        let id2 = upsert_page(&mut conn, &p).unwrap();
        assert_eq!(
            id1, id2,
            "conformed rewrite of identical content superseded"
        );
        let versions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages WHERE path = ?1",
                params!["notes/idem.md"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(versions, 1);
    }

    /// A producer that already writes a `type` keeps it verbatim — the
    /// choke point repairs, it never overrules.
    #[test]
    fn an_explicit_producer_type_survives_the_choke_point() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let mut p = page(ws, proj, "notes/custom.md", "body");
        p.frontmatter_json = serde_json::json!({"type": "Custom Kind"});
        let id = upsert_page(&mut conn, &p).unwrap();
        let fm: String = conn
            .query_row(
                "SELECT frontmatter_json FROM pages WHERE id = ?1",
                params![id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        let fm: serde_json::Value = serde_json::from_str(&fm).unwrap();
        assert_eq!(fm["type"], "Custom Kind");
    }

    #[test]
    fn upsert_page_supersedes_on_frontmatter_change() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let mut p1 = page(ws, proj, "_slots/project_context.md", "same body");
        p1.frontmatter_json = serde_json::json!({
            "title": "Project context",
            "slot_kind": "state",
        });
        let id1 = upsert_page(&mut conn, &p1).unwrap();

        let mut p2 = p1.clone();
        p2.frontmatter_json = serde_json::json!({
            "title": "Project context",
            "slot_kind": "invariant",
        });
        let id2 = upsert_page(&mut conn, &p2).unwrap();

        assert_ne!(id1, id2, "frontmatter-only changes must supersede");
        let latest_frontmatter: String = conn
            .query_row(
                "SELECT frontmatter_json FROM pages WHERE id = ?1 AND is_latest = 1",
                params![id2.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            latest_frontmatter.contains("invariant"),
            "latest row should store the updated slot_kind"
        );
    }

    #[test]
    fn upsert_page_persists_and_resolves_links() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let mut source = page(ws, proj, "concepts/source.md", "see target");
        source.links = vec![PagePath::new("decisions/target.md").unwrap().into()];
        let source_id = upsert_page(&mut conn, &source).unwrap();

        let unresolved: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM links \
                 WHERE from_page_id = ?1 AND to_path = ?2 AND to_page_id IS NULL",
                params![source_id.as_bytes(), "decisions/target.md"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unresolved, 1, "forward link should persist unresolved");

        let target_id = upsert_page(
            &mut conn,
            &page(ws, proj, "decisions/target.md", "target body"),
        )
        .unwrap();

        let resolved: Option<Vec<u8>> = conn
            .query_row(
                "SELECT to_page_id FROM links WHERE from_page_id = ?1 AND to_path = ?2",
                params![source_id.as_bytes(), "decisions/target.md"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(resolved.as_deref(), Some(&target_id.as_bytes()[..]));
    }

    /// A `[[infra:runbooks/02.md]]` link from one project resolves to a page
    /// in a sibling project once that page exists — the cross-project edge.
    #[test]
    fn upsert_page_resolves_cross_project_link() {
        let (_tmp, mut conn, ws, scratch) = fresh_db();
        let infra = get_or_create_project(&mut conn, &ws, "infra", None).unwrap();

        let mut source = page(ws, scratch, "concepts/dep.md", "depends on infra runbook");
        source.links = vec![LinkTarget {
            workspace: None,
            project: Some("infra".into()),
            path: PagePath::new("runbooks/02.md").unwrap(),
            relation: None,
        }];
        let source_id = upsert_page(&mut conn, &source).unwrap();

        // Persisted with the scope, unresolved until the target project's page exists.
        let (to_project, resolved): (Option<String>, Option<Vec<u8>>) = conn
            .query_row(
                "SELECT to_project, to_page_id FROM links \
                 WHERE from_page_id = ?1 AND to_path = ?2",
                params![source_id.as_bytes(), "runbooks/02.md"],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(to_project.as_deref(), Some("infra"));
        assert!(
            resolved.is_none(),
            "cross-project link is unresolved before the target exists"
        );

        // Create the target in `infra` → the forward link repoints across projects.
        let target_id =
            upsert_page(&mut conn, &page(ws, infra, "runbooks/02.md", "the runbook")).unwrap();
        let resolved: Option<Vec<u8>> = conn
            .query_row(
                "SELECT to_page_id FROM links WHERE from_page_id = ?1 AND to_path = ?2",
                params![source_id.as_bytes(), "runbooks/02.md"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            resolved.as_deref(),
            Some(&target_id.as_bytes()[..]),
            "link must resolve across projects once the target lands"
        );
    }

    /// `[[_global:path]]` from a page outside the default workspace resolves
    /// to the reserved `_global` project there, and the stored row names
    /// that workspace (issue #1042).
    #[test]
    fn upsert_page_resolves_global_link_from_another_workspace() {
        let (_tmp, mut conn, default_ws, _scratch) = fresh_db();
        let global = get_or_create_project(
            &mut conn,
            &default_ws,
            ai_memory_core::GLOBAL_SCOPE_PROJECT,
            None,
        )
        .unwrap();
        let other_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let other_proj = get_or_create_project(&mut conn, &other_ws, "embodied-ai", None).unwrap();

        let mut source = page(
            other_ws,
            other_proj,
            "notes/here.md",
            "see the standing rule",
        );
        source.links = vec![LinkTarget {
            workspace: None,
            project: Some(ai_memory_core::GLOBAL_SCOPE_PROJECT.into()),
            path: PagePath::new("python-env.md").unwrap(),
            relation: None,
        }];
        let source_id = upsert_page(&mut conn, &source).unwrap();

        let (to_workspace, to_project, resolved): (
            Option<String>,
            Option<String>,
            Option<Vec<u8>>,
        ) = conn
            .query_row(
                "SELECT to_workspace, to_project, to_page_id FROM links \
                 WHERE from_page_id = ?1 AND to_path = ?2",
                params![source_id.as_bytes(), "python-env.md"],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            to_workspace.as_deref(),
            Some(ai_memory_core::DEFAULT_WORKSPACE_NAME)
        );
        assert_eq!(
            to_project.as_deref(),
            Some(ai_memory_core::GLOBAL_SCOPE_PROJECT)
        );
        assert!(resolved.is_none(), "forward link stays unresolved");

        let target_id = upsert_page(
            &mut conn,
            &page(default_ws, global, "python-env.md", "use the venv"),
        )
        .unwrap();
        let resolved: Option<Vec<u8>> = conn
            .query_row(
                "SELECT to_page_id FROM links WHERE from_page_id = ?1 AND to_path = ?2",
                params![source_id.as_bytes(), "python-env.md"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            resolved.as_deref(),
            Some(&target_id.as_bytes()[..]),
            "[[_global:path]] must resolve in default/_global, not other/_global"
        );
    }

    /// Pre-fix rows stored `[[_global:path]]` with `to_workspace` NULL. A
    /// later write of the reserved page must still pick them up.
    #[test]
    fn writing_a_global_page_heals_legacy_null_workspace_edges() {
        let (_tmp, mut conn, default_ws, _scratch) = fresh_db();
        let global = get_or_create_project(
            &mut conn,
            &default_ws,
            ai_memory_core::GLOBAL_SCOPE_PROJECT,
            None,
        )
        .unwrap();
        let other_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let other_proj = get_or_create_project(&mut conn, &other_ws, "embodied-ai", None).unwrap();

        let source_id = upsert_page(
            &mut conn,
            &page(other_ws, other_proj, "notes/here.md", "body"),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO links \
                 (from_page_id, to_page_id, to_workspace, to_project, to_path, link_type) \
             VALUES (?1, NULL, NULL, ?2, 'python-env.md', 'references')",
            params![source_id.as_bytes(), ai_memory_core::GLOBAL_SCOPE_PROJECT],
        )
        .unwrap();

        let target_id = upsert_page(
            &mut conn,
            &page(default_ws, global, "python-env.md", "use the venv"),
        )
        .unwrap();
        let resolved: Option<Vec<u8>> = conn
            .query_row(
                "SELECT to_page_id FROM links WHERE from_page_id = ?1 AND to_path = ?2",
                params![source_id.as_bytes(), "python-env.md"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            resolved.as_deref(),
            Some(&target_id.as_bytes()[..]),
            "a NULL-workspace _global edge must resolve when default/_global is written"
        );
    }

    /// A sibling-project `[[infra:path]]` from a non-default workspace still
    /// resolves in that workspace, not in `default`.
    #[test]
    fn upsert_page_project_only_non_global_stays_in_source_workspace() {
        let (_tmp, mut conn, default_ws, _scratch) = fresh_db();
        let _default_infra = get_or_create_project(&mut conn, &default_ws, "infra", None).unwrap();
        let other_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let other_proj = get_or_create_project(&mut conn, &other_ws, "embodied-ai", None).unwrap();
        let other_infra = get_or_create_project(&mut conn, &other_ws, "infra", None).unwrap();

        let mut source = page(other_ws, other_proj, "notes/here.md", "depends on infra");
        source.links = vec![LinkTarget {
            workspace: None,
            project: Some("infra".into()),
            path: PagePath::new("runbooks/02.md").unwrap(),
            relation: None,
        }];
        let source_id = upsert_page(&mut conn, &source).unwrap();
        let target_id = upsert_page(
            &mut conn,
            &page(other_ws, other_infra, "runbooks/02.md", "the runbook"),
        )
        .unwrap();
        let (to_workspace, resolved): (Option<String>, Option<Vec<u8>>) = conn
            .query_row(
                "SELECT to_workspace, to_page_id FROM links \
                 WHERE from_page_id = ?1 AND to_path = ?2",
                params![source_id.as_bytes(), "runbooks/02.md"],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            to_workspace, None,
            "non-global project-only stays NULL workspace"
        );
        assert_eq!(resolved.as_deref(), Some(&target_id.as_bytes()[..]));
    }

    /// Store-boundary defense in depth: an unbounded handoff field or list
    /// (a caller that skipped its own cap) is bounded before it reaches the
    /// DB, so pathological content cannot grow the store without limit.
    #[test]
    fn insert_handoff_bounds_oversized_fields_at_the_store() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let huge = "x".repeat(HANDOFF_FIELD_MAX_BYTES * 3);
        let many: Vec<String> = (0..HANDOFF_LIST_MAX_ITEMS * 2)
            .map(|i| format!("step {i}"))
            .collect();
        let new = NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: None,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: None,
            summary: huge.clone(),
            open_questions: vec![huge.clone()],
            next_steps: many,
            files_touched: vec![],
            owner_user: None,
        };
        let id = insert_handoff(&mut conn, &new).unwrap();

        let (summary, open_q, next_s): (String, String, String) = conn
            .query_row(
                "SELECT summary, open_questions, next_steps FROM handoffs WHERE id = ?1",
                params![&id.as_bytes()[..]],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert!(
            summary.len() <= HANDOFF_FIELD_MAX_BYTES,
            "summary must be bounded: {} bytes",
            summary.len()
        );
        let open: Vec<String> = serde_json::from_str(&open_q).unwrap();
        assert!(
            open[0].len() <= HANDOFF_FIELD_MAX_BYTES,
            "list item bounded"
        );
        let steps: Vec<String> = serde_json::from_str(&next_s).unwrap();
        assert!(
            steps.len() <= HANDOFF_LIST_MAX_ITEMS,
            "list length bounded: {}",
            steps.len()
        );
    }

    /// Handoff state machine: insert → Open; accept_handoff → Accepted
    /// with accepted_by stamped. Calling accept again must be safe
    /// (idempotent at the DB level) because hooks fire-and-forget.
    #[test]
    fn accept_handoff_transitions_open_to_accepted() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let new = NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: None,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: None,
            summary: "test summary".into(),
            open_questions: vec![],
            next_steps: vec![],
            files_touched: vec![],
            owner_user: None,
        };
        let id = insert_handoff(&mut conn, &new).unwrap();

        // Pre-state: Open, accepted_by NULL.
        let (state, accepted_by): (String, Option<String>) = conn
            .query_row(
                "SELECT state, accepted_by FROM handoffs WHERE id = ?1",
                params![&id.as_bytes()[..]],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "open");
        assert!(accepted_by.is_none());

        accept_handoff(&mut conn, &handoff_acceptance(id, ws, proj)).unwrap();
        let (state, accepted_by): (String, Option<String>) = conn
            .query_row(
                "SELECT state, accepted_by FROM handoffs WHERE id = ?1",
                params![&id.as_bytes()[..]],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "accepted");
        assert_eq!(accepted_by.as_deref(), Some("codex"));

        // Idempotency: accepting an already-accepted handoff must
        // either succeed silently or fail clearly, never corrupt
        // the row. (Current impl is a no-op UPDATE with a state
        // guard.)
        let second = accept_handoff(&mut conn, &handoff_acceptance(id, ws, proj));
        assert!(second.is_ok(), "double-accept must not error");
    }

    #[test]
    fn lifecycle_only_receiver_releases_its_handoff_and_cannot_reclaim_after_end() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let receiver = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: receiver,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::Codex,
                cwd: Some("/repo".into()),
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        let new_handoff = || NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: None,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: Some("/repo".into()),
            summary: "real pending work".into(),
            open_questions: vec![],
            next_steps: vec![],
            files_touched: vec![],
            owner_user: None,
        };
        let handoff_id = insert_handoff(&mut conn, &new_handoff()).unwrap();
        let mut claim = handoff_acceptance(handoff_id, ws, proj);
        claim.accepting_session = Some(receiver);
        assert!(accept_handoff(&mut conn, &claim).unwrap());
        let second_handoff = insert_handoff(&mut conn, &new_handoff()).unwrap();
        let mut duplicate_start = handoff_acceptance(second_handoff, ws, proj);
        duplicate_start.accepting_session = Some(receiver);
        assert!(
            !accept_handoff(&mut conn, &duplicate_start).unwrap(),
            "a repeated SessionStart must not consume a second handoff"
        );

        assert_eq!(
            end_lifecycle_only_session(&mut conn, &receiver).unwrap(),
            LifecycleOnlyEndOutcome::Ended {
                reopened_handoff: Some(handoff_id)
            }
        );
        let (state, accepted_by, accepted_at, accepted_session): (
            String,
            Option<String>,
            Option<i64>,
            Option<Vec<u8>>,
        ) = conn
            .query_row(
                "SELECT state, accepted_by, accepted_at, accepted_by_session \
                 FROM handoffs WHERE id = ?1",
                params![handoff_id.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(state, "open");
        assert!(accepted_by.is_none());
        assert!(accepted_at.is_none());
        assert!(accepted_session.is_none());
        let (ended_at, summary_page): (Option<i64>, Option<Vec<u8>>) = conn
            .query_row(
                "SELECT ended_at, summary_page_id FROM sessions WHERE id = ?1",
                params![receiver.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(ended_at.is_some());
        assert!(summary_page.is_none());
        assert_eq!(audit_row_for(&conn, "release_lifecycle_only_handoff").0, 1);
        let second_state: String = conn
            .query_row(
                "SELECT state FROM handoffs WHERE id = ?1",
                params![second_handoff.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(second_state, "open");

        let next_handoff = insert_handoff(&mut conn, &new_handoff()).unwrap();
        let mut stale_claim = handoff_acceptance(next_handoff, ws, proj);
        stale_claim.accepting_session = Some(receiver);
        let error = accept_handoff(&mut conn, &stale_claim)
            .expect_err("an out-of-order startup fetch must not bind to an ended session");
        assert!(matches!(error, StoreError::InvalidState(_)));
        let state: String = conn
            .query_row(
                "SELECT state FROM handoffs WHERE id = ?1",
                params![next_handoff.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "open");
    }

    #[test]
    fn lifecycle_only_end_compare_and_set_yields_to_substantive_observation() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let receiver = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: receiver,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::Codex,
                cwd: Some("/repo".into()),
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        let handoff_id = insert_handoff(
            &mut conn,
            &NewHandoff {
                workspace_id: ws,
                project_id: proj,
                from_session_id: None,
                from_agent: AgentKind::ClaudeCode,
                to_agent: None,
                cwd: None,
                summary: "continue".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();
        let mut claim = handoff_acceptance(handoff_id, ws, proj);
        claim.accepting_session = Some(receiver);
        assert!(accept_handoff(&mut conn, &claim).unwrap());
        insert_observation(
            &mut conn,
            &NewObservation {
                occurred_at: None,
                session_id: receiver,
                workspace_id: ws,
                project_id: proj,
                kind: ObservationKind::PreToolUse,
                extension: None,
                source_event: None,
                title: "Read".into(),
                body: "README.md".into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
        )
        .unwrap();

        assert_eq!(
            end_lifecycle_only_session(&mut conn, &receiver).unwrap(),
            LifecycleOnlyEndOutcome::Substantive
        );
        let ended_at: Option<i64> = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![receiver.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(ended_at.is_none());
        let state: String = conn
            .query_row(
                "SELECT state FROM handoffs WHERE id = ?1",
                params![handoff_id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "accepted");
    }

    /// Pins the two-sided invariant with `is_ephemeral_session` in
    /// ai-memory-hooks/src/router.rs: a session with only `session-start`,
    /// `stop`, `session-end` (the #662 OpenCode internal-session shape) has
    /// no positive-work observation and must end as `Ended`, not
    /// `Substantive`.
    #[test]
    fn end_lifecycle_only_session_treats_stop_only_session_as_ended() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let receiver = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: receiver,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::OpenCode,
                cwd: Some("/repo".into()),
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        insert_observation(
            &mut conn,
            &NewObservation {
                occurred_at: None,
                session_id: receiver,
                workspace_id: ws,
                project_id: proj,
                kind: ObservationKind::Stop,
                extension: None,
                source_event: None,
                title: "stop".into(),
                body: String::new(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
        )
        .unwrap();

        assert_eq!(
            end_lifecycle_only_session(&mut conn, &receiver).unwrap(),
            LifecycleOnlyEndOutcome::Ended {
                reopened_handoff: None
            },
            "a Stop-only session has no user-prompt/pre-tool-use/post-tool-use \
             observation, so it must be classified ended, not substantive"
        );
    }

    /// Companion to the Stop-only case above: a `user-prompt` observation
    /// alone (no lifecycle bookends yet inserted beyond SessionStart) makes
    /// the session substantive.
    #[test]
    fn end_lifecycle_only_session_treats_user_prompt_as_substantive() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let receiver = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: receiver,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::OpenCode,
                cwd: Some("/repo".into()),
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        insert_observation(
            &mut conn,
            &NewObservation {
                occurred_at: None,
                session_id: receiver,
                workspace_id: ws,
                project_id: proj,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "hello".into(),
                body: "do the thing".into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
        )
        .unwrap();

        assert_eq!(
            end_lifecycle_only_session(&mut conn, &receiver).unwrap(),
            LifecycleOnlyEndOutcome::Substantive
        );
    }

    /// The writer's lifecycle-only re-check and the reader's existence query
    /// (the router's early SessionEnd decision) must classify every
    /// observation kind alike: a disagreement would have the writer revert the
    /// router's verdict on a session the router just rendered a page for.
    #[test]
    fn the_lifecycle_only_verdict_follows_the_reader_predicate() {
        let (tmp, mut conn, ws, proj) = fresh_db();
        let reader = crate::reader::ReaderPool::new(&tmp.path().join("test.sqlite"), 1).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for kind in [
            ObservationKind::SessionStart,
            ObservationKind::UserPrompt,
            ObservationKind::PreToolUse,
            ObservationKind::PostToolUse,
            ObservationKind::PreCompact,
            ObservationKind::PostCompaction,
            ObservationKind::Notification,
            ObservationKind::Stop,
            ObservationKind::SessionEnd,
            ObservationKind::Other,
        ] {
            let session = SessionId::new();
            begin_session(
                &mut conn,
                &NewSession {
                    occurred_at: None,
                    id: session,
                    workspace_id: ws,
                    project_id: proj,
                    agent_kind: AgentKind::OpenCode,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                },
            )
            .unwrap();
            insert_observation(
                &mut conn,
                &NewObservation {
                    occurred_at: None,
                    session_id: session,
                    workspace_id: ws,
                    project_id: proj,
                    kind,
                    extension: None,
                    source_event: None,
                    title: "t".into(),
                    body: "b".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
            )
            .unwrap();
            // Asked before the writer ends the session: the question is the
            // same one, put to the rows as they are.
            let reader_says_substantive = runtime
                .block_on(reader.session_has_substantive_observation(ws, proj, session))
                .unwrap();
            let writer_says_substantive = matches!(
                end_lifecycle_only_session(&mut conn, &session).unwrap(),
                LifecycleOnlyEndOutcome::Substantive
            );
            assert_eq!(
                reader_says_substantive, writer_says_substantive,
                "{kind:?}: reader and writer classify the same single-row session differently"
            );
        }
    }

    #[test]
    fn automatic_handoffs_supersede_only_the_same_normalized_directory() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let insert = |conn: &mut Connection, cwd: &str| {
            let session = ended_session(conn, ws, proj);
            insert_handoff(
                conn,
                &NewHandoff {
                    workspace_id: ws,
                    project_id: proj,
                    from_session_id: Some(session),
                    from_agent: AgentKind::ClaudeCode,
                    to_agent: None,
                    cwd: Some(cwd.into()),
                    summary: "continue".into(),
                    open_questions: vec![],
                    next_steps: vec![],
                    files_touched: vec![],
                    owner_user: None,
                },
            )
            .unwrap()
        };
        for (first, next, expected) in [
            (r"C:\Work\Repo", "c:/work/repo", "expired"),
            (r"\\Host\Share\Repo", "//host/share/repo", "expired"),
            ("/Work/Repo", "/work/repo", "open"),
            (r"D:\Repo", "d:/repo/sub", "open"),
            (r"E:\Repo", "e:/repo-next", "open"),
        ] {
            let id = insert(&mut conn, first);
            insert(&mut conn, next);
            let state: String = conn
                .query_row(
                    "SELECT state FROM handoffs WHERE id = ?1",
                    params![id.as_bytes()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(state, expected, "{first} followed by {next}");
        }
    }

    #[test]
    fn failed_auto_handoff_insert_rolls_back_same_cwd_expiration() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let first_session = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: first_session,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: Some("/repo".into()),
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        let handoff = |session_id| NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: Some(session_id),
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: Some("/repo".into()),
            summary: "continue".into(),
            open_questions: vec![],
            next_steps: vec![],
            files_touched: vec![],
            owner_user: None,
        };
        let first = insert_handoff(&mut conn, &handoff(first_session)).unwrap();

        let error = insert_handoff(&mut conn, &handoff(SessionId::new()))
            .expect_err("a missing source session must violate the foreign key");
        assert!(matches!(error, StoreError::Sqlite(_)));
        let state: String = conn
            .query_row(
                "SELECT state FROM handoffs WHERE id = ?1",
                params![first.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            state, "open",
            "the failed transaction must restore the prior handoff"
        );
        assert_eq!(
            audit_row_for(&conn, "expire_superseded_handoffs").0,
            0,
            "the rolled-back expiration must leave no audit row"
        );
    }

    /// The handoff lifecycle (insert / accept / cancel) writes audit rows,
    /// scoped to the handoff's workspace/project, with a NULL author (handoffs
    /// are agent/session-keyed, not owned by a DB user).
    #[test]
    fn audit_log_records_handoff_lifecycle_with_null_author() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let new = || NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: None,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: None,
            summary: "s".into(),
            open_questions: vec![],
            next_steps: vec![],
            files_touched: vec![],
            owner_user: None,
        };
        let id = insert_handoff(&mut conn, &new()).unwrap();
        accept_handoff(&mut conn, &handoff_acceptance(id, ws, proj)).unwrap();
        let id2 = insert_handoff(&mut conn, &new()).unwrap();
        assert!(cancel_handoff(&mut conn, &id2, &ws, &proj, &OwnerFilter::Any).unwrap());

        for op in ["insert_handoff", "accept_handoff", "cancel_handoff"] {
            let (count, author) = audit_row_for(&conn, op);
            assert!(count >= 1, "{op} must be audited");
            assert!(author.is_none(), "{op} audit author must be NULL");
        }
        assert_eq!(
            audit_row_for(&conn, "insert_handoff").0,
            2,
            "two inserts → two rows"
        );
        // Idempotent misses stay out of the trail: a double-accept and a
        // cancel of an already-accepted handoff change no row, audit nothing.
        accept_handoff(&mut conn, &handoff_acceptance(id, ws, proj)).unwrap();
        assert!(!cancel_handoff(&mut conn, &id, &ws, &proj, &OwnerFilter::Any).unwrap());
        assert_eq!(
            audit_row_for(&conn, "accept_handoff").0,
            1,
            "a no-op double-accept must not write a second audit row"
        );
        assert_eq!(
            audit_row_for(&conn, "cancel_handoff").0,
            1,
            "cancelling a non-open handoff must not write an audit row"
        );
        let ws_bytes: Option<Vec<u8>> = conn
            .query_row(
                "SELECT workspace_id FROM audit_log WHERE op = 'accept_handoff'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            ws_bytes.as_deref(),
            Some(&ws.as_bytes()[..]),
            "handoff audit is scoped to its workspace"
        );
    }

    /// The stored cwd is normalized (trailing path separator stripped) at insert time
    /// so trailing-slash drift between agent payloads cannot break the next
    /// session's path-boundary match. Covers both manual and auto handoffs,
    /// since both go through `insert_handoff`.
    #[test]
    fn insert_handoff_strips_trailing_separator_from_cwd() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let new = NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: None,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: Some(std::path::PathBuf::from("/home/u/repo/")),
            summary: "trailing slash".into(),
            open_questions: vec![],
            next_steps: vec![],
            files_touched: vec![],
            owner_user: None,
        };
        let id = insert_handoff(&mut conn, &new).unwrap();
        let cwd: Option<String> = conn
            .query_row(
                "SELECT cwd FROM handoffs WHERE id = ?1",
                params![&id.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cwd.as_deref(), Some("/home/u/repo"));

        let windows = NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: None,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: Some(std::path::PathBuf::from(r"C:\repo\")),
            summary: "trailing backslash".into(),
            open_questions: vec![],
            next_steps: vec![],
            files_touched: vec![],
            owner_user: None,
        };
        let id = insert_handoff(&mut conn, &windows).unwrap();
        let cwd: Option<String> = conn
            .query_row(
                "SELECT cwd FROM handoffs WHERE id = ?1",
                params![&id.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cwd.as_deref(), Some(r"C:\repo"));
    }

    #[test]
    fn cancel_handoff_transitions_open_to_expired() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let new = NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: None,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: None,
            summary: "accidental handoff".into(),
            open_questions: vec![],
            next_steps: vec![],
            files_touched: vec![],
            owner_user: None,
        };
        let id = insert_handoff(&mut conn, &new).unwrap();

        assert!(cancel_handoff(&mut conn, &id, &ws, &proj, &OwnerFilter::Any).unwrap());
        let state: String = conn
            .query_row(
                "SELECT state FROM handoffs WHERE id = ?1",
                params![&id.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "expired");

        assert!(
            !cancel_handoff(&mut conn, &id, &ws, &proj, &OwnerFilter::Any).unwrap(),
            "double-cancel should be a no-op"
        );
    }

    /// Supported hook agents persist concrete agent_kind values. V01's CHECK
    /// omitted agents added after launch; regression for hook-router WARNs.
    #[test]
    fn begin_session_accepts_all_supported_agent_kinds() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        for agent_kind in AgentKind::ALL {
            let sid = SessionId::new();
            begin_session(
                &mut conn,
                &NewSession {
                    occurred_at: None,
                    id: sid,
                    workspace_id: ws,
                    project_id: proj,
                    agent_kind,
                    cwd: Some(std::path::PathBuf::from(r"C:\GIT\ai-memory")),
                    actor_user: None,
                    origin: None,
                },
            )
            .unwrap();

            let stored: String = conn
                .query_row(
                    "SELECT agent_kind FROM sessions WHERE id = ?1",
                    params![&sid.as_bytes()[..]],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(stored, agent_kind.as_str());
        }
    }

    /// end_session links the synthesised summary page so callers can
    /// jump straight from session row to summary.
    #[test]
    fn end_session_links_summary_page_when_provided() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        let page_id = upsert_page(
            &mut conn,
            &page(ws, proj, "sessions/abc.md", "summary body"),
        )
        .unwrap();
        end_session(&mut conn, &sid, Some(&page_id)).unwrap();

        let summary: Option<Vec<u8>> = conn
            .query_row(
                "SELECT summary_page_id FROM sessions WHERE id = ?1",
                params![&sid.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            summary.is_some(),
            "summary_page_id must persist when supplied"
        );
        let bytes = summary.unwrap();
        assert_eq!(bytes.len(), 16);
        assert_eq!(&bytes[..], &page_id.as_bytes()[..]);
    }

    /// end_session without a summary leaves the column NULL — the
    /// session ended but no page was synthesised (e.g. zero
    /// observations recorded). This must not be confused with the
    /// summary-linked case.
    #[test]
    fn end_session_without_summary_page_id_leaves_null() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        end_session(&mut conn, &sid, None).unwrap();
        let summary: Option<Vec<u8>> = conn
            .query_row(
                "SELECT summary_page_id FROM sessions WHERE id = ?1",
                params![&sid.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert!(summary.is_none());
    }

    /// `occurred_at` lets a caller (backfill) stamp a session with the
    /// transcript's own original start time instead of import time.
    #[test]
    fn begin_session_with_occurred_at_stamps_started_at_from_it() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        let original: i64 = 1_757_505_600_000_000; // 2025-09-10T12:00:00Z
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: Some(original),
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        let started_at: i64 = conn
            .query_row(
                "SELECT started_at FROM sessions WHERE id = ?1",
                params![&sid.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(started_at, original);
    }

    /// Without `occurred_at`, `begin_session` keeps stamping "now" — the
    /// live-capture behaviour must not regress.
    #[test]
    fn begin_session_without_occurred_at_stamps_now() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        let before = Timestamp::now().as_microsecond();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        let after = Timestamp::now().as_microsecond();
        let started_at: i64 = conn
            .query_row(
                "SELECT started_at FROM sessions WHERE id = ?1",
                params![&sid.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            (before..=after).contains(&started_at),
            "started_at {started_at} must fall within [{before}, {after}]"
        );
    }

    /// `end_session`'s `occurred_at` param stamps `ended_at` with the
    /// original event time (e.g. backfill's last transcript event) rather
    /// than import time.
    #[test]
    fn end_session_with_occurred_at_stamps_ended_at_from_it() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        let original: i64 = 1_757_505_900_000_000; // 2025-09-10T12:05:00Z
        end_session_row(&conn, &sid, None, Some(original)).unwrap();
        let ended_at: i64 = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![&sid.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ended_at, original);
    }

    /// `insert_observation`'s `occurred_at` stamps `created_at` with the
    /// original event time instead of import time.
    #[test]
    fn insert_observation_with_occurred_at_stamps_created_at_from_it() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        let original: i64 = 1_757_505_660_000_000; // 2025-09-10T12:01:00Z
        let obs_id = insert_observation(
            &mut conn,
            &NewObservation {
                occurred_at: Some(original),
                session_id: sid,
                workspace_id: ws,
                project_id: proj,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "hook".into(),
                body: "observation".into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
        )
        .unwrap();
        let created_at: i64 = conn
            .query_row(
                "SELECT created_at FROM observations WHERE id = ?1",
                params![&obs_id.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(created_at, original);
    }

    /// Without `occurred_at`, `insert_observation` keeps stamping "now".
    #[test]
    fn insert_observation_without_occurred_at_stamps_now() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        let before = Timestamp::now().as_microsecond();
        let obs_id = insert_observation(
            &mut conn,
            &NewObservation {
                occurred_at: None,
                session_id: sid,
                workspace_id: ws,
                project_id: proj,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "hook".into(),
                body: "observation".into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
        )
        .unwrap();
        let after = Timestamp::now().as_microsecond();
        let created_at: i64 = conn
            .query_row(
                "SELECT created_at FROM observations WHERE id = ?1",
                params![&obs_id.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            (before..=after).contains(&created_at),
            "created_at {created_at} must fall within [{before}, {after}]"
        );
    }

    // --- repair_session_times ----------------------------------------------

    fn ended_session(conn: &mut Connection, ws: WorkspaceId, proj: ProjectId) -> SessionId {
        let sid = SessionId::new();
        begin_session(conn, &hook_session(sid, ws, proj, None)).unwrap();
        end_session(conn, &sid, None).unwrap();
        sid
    }

    fn open_session(conn: &mut Connection, ws: WorkspaceId, proj: ProjectId) -> SessionId {
        let sid = SessionId::new();
        begin_session(conn, &hook_session(sid, ws, proj, None)).unwrap();
        sid
    }

    fn session_times(conn: &Connection, sid: SessionId) -> (i64, Option<i64>) {
        conn.query_row(
            "SELECT started_at, ended_at FROM sessions WHERE id = ?1",
            params![&sid.as_bytes()[..]],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }

    /// A candidate scoped correctly, with sane, past times that postdate the
    /// row's flattened `started_at`, is applied and reported as repaired.
    #[test]
    fn repair_session_times_applies_a_valid_candidate() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = ended_session(&mut conn, ws, proj);
        let now = Timestamp::now().as_microsecond();
        let new_started = now - 1_000_000_000;
        let new_ended = now - 999_000_000;
        let summary = repair_session_times(
            &mut conn,
            ws,
            proj,
            &[SessionTimesCandidate {
                session_id: sid,
                started_at_us: new_started,
                ended_at_us: Some(new_ended),
            }],
            now,
            None,
            true,
        )
        .unwrap();
        assert_eq!(summary.repaired.len(), 1, "{summary:?}");
        assert!(summary.skipped.is_empty());
        assert_eq!(session_times(&conn, sid), (new_started, Some(new_ended)));
    }

    /// `commit = false` performs the same validation and write, then rolls
    /// back — a real dry run, not a separate code path. The audit row this
    /// writes must roll back with it.
    #[test]
    fn repair_session_times_dry_run_writes_nothing() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = ended_session(&mut conn, ws, proj);
        let (original_started, original_ended) = session_times(&conn, sid);
        let now = Timestamp::now().as_microsecond();
        let summary = repair_session_times(
            &mut conn,
            ws,
            proj,
            &[SessionTimesCandidate {
                session_id: sid,
                started_at_us: now - 1_000_000_000,
                ended_at_us: Some(now - 999_000_000),
            }],
            now,
            None,
            false,
        )
        .unwrap();
        assert_eq!(summary.repaired.len(), 1, "the report is still computed");
        assert_eq!(
            session_times(&conn, sid),
            (original_started, original_ended),
            "a dry run must not write anything"
        );
        let audit_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE op = 'repair_session_times'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            audit_rows, 0,
            "a dry run must not leave an audit row either"
        );
    }

    /// A repaired batch writes one `audit_log` row for the whole call, with
    /// the repaired session's old/new times recorded in `detail` — the
    /// reversibility backing an operator relies on after `--confirm`.
    #[test]
    fn repair_session_times_writes_one_audit_row_with_before_after_detail() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = ended_session(&mut conn, ws, proj);
        let now = Timestamp::now().as_microsecond();
        let new_started = now - 1_000_000_000;
        repair_session_times(
            &mut conn,
            ws,
            proj,
            &[SessionTimesCandidate {
                session_id: sid,
                started_at_us: new_started,
                ended_at_us: None,
            }],
            now,
            None,
            true,
        )
        .unwrap();
        let (op, detail): (String, String) = conn
            .query_row(
                "SELECT op, detail FROM audit_log WHERE op = 'repair_session_times'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(op, "repair_session_times");
        let detail: serde_json::Value = serde_json::from_str(&detail).unwrap();
        let sessions = detail["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1, "{detail}");
        assert_eq!(sessions[0]["session_id"], sid.to_string());
        assert_eq!(sessions[0]["new_started_at_us"], new_started);
    }

    /// Adversarial: a session id that belongs to a different project than
    /// the scope the caller passed must be reported `NotFound` and left
    /// untouched — the same scope containment `purge_session` enforces.
    /// Control: a sibling session actually inside the requested scope is
    /// repaired in the same batch.
    #[test]
    fn repair_session_times_does_not_touch_a_session_of_another_project() {
        let (_tmp, mut conn, ws, proj_a) = fresh_db();
        let proj_b = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let sid_a = ended_session(&mut conn, ws, proj_a);
        let sid_b = ended_session(&mut conn, ws, proj_b);
        let (original_started_b, original_ended_b) = session_times(&conn, sid_b);
        let now = Timestamp::now().as_microsecond();
        let new_started = now - 1_000_000_000;

        let summary = repair_session_times(
            &mut conn,
            ws,
            proj_a,
            &[
                SessionTimesCandidate {
                    session_id: sid_a,
                    started_at_us: new_started,
                    ended_at_us: None,
                },
                SessionTimesCandidate {
                    session_id: sid_b,
                    started_at_us: new_started,
                    ended_at_us: None,
                },
            ],
            now,
            None,
            true,
        )
        .unwrap();

        assert_eq!(summary.repaired.len(), 1, "{summary:?}");
        assert_eq!(summary.repaired[0].session_id, sid_a, "control must apply");
        assert_eq!(summary.skipped.len(), 1);
        assert_eq!(summary.skipped[0].session_id, sid_b);
        assert_eq!(summary.skipped[0].reason, SessionTimesSkipReason::NotFound);
        assert_eq!(
            session_times(&conn, sid_b),
            (original_started_b, original_ended_b),
            "a session scoped to project B must not be rewritten by a call scoped to project A"
        );
    }

    /// Adversarial: a session id that belongs to a different WORKSPACE (same
    /// project name, different workspace, so same-named projects do not
    /// collide) must also be `NotFound` and untouched. Control: a sibling
    /// session in the requested workspace is repaired in the same batch.
    #[test]
    fn repair_session_times_does_not_touch_a_session_of_another_workspace() {
        let (_tmp, mut conn, ws_a, proj_a) = fresh_db();
        let ws_b = get_or_create_workspace(&mut conn, "other-workspace").unwrap();
        let proj_b = get_or_create_project(&mut conn, &ws_b, "scratch", None).unwrap();
        let sid_a = ended_session(&mut conn, ws_a, proj_a);
        let sid_b = ended_session(&mut conn, ws_b, proj_b);
        let (original_started_b, original_ended_b) = session_times(&conn, sid_b);
        let now = Timestamp::now().as_microsecond();
        let new_started = now - 1_000_000_000;

        let summary = repair_session_times(
            &mut conn,
            ws_a,
            proj_a,
            &[
                SessionTimesCandidate {
                    session_id: sid_a,
                    started_at_us: new_started,
                    ended_at_us: None,
                },
                SessionTimesCandidate {
                    session_id: sid_b,
                    started_at_us: new_started,
                    ended_at_us: None,
                },
            ],
            now,
            None,
            true,
        )
        .unwrap();

        assert_eq!(summary.repaired.len(), 1, "{summary:?}");
        assert_eq!(summary.repaired[0].session_id, sid_a, "control must apply");
        assert_eq!(summary.skipped.len(), 1);
        assert_eq!(summary.skipped[0].session_id, sid_b);
        assert_eq!(summary.skipped[0].reason, SessionTimesSkipReason::NotFound);
        assert_eq!(
            session_times(&conn, sid_b),
            (original_started_b, original_ended_b),
            "a session in another workspace must not be rewritten"
        );
    }

    /// A session id absent from the store entirely is also `NotFound` — the
    /// same code path as cross-project, so nonexistence never leaks a
    /// distinguishable status.
    #[test]
    fn repair_session_times_reports_unknown_session_as_not_found() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let now = Timestamp::now().as_microsecond();
        let summary = repair_session_times(
            &mut conn,
            ws,
            proj,
            &[SessionTimesCandidate {
                session_id: SessionId::new(),
                started_at_us: now - 1_000_000,
                ended_at_us: None,
            }],
            now,
            None,
            true,
        )
        .unwrap();
        assert!(summary.repaired.is_empty());
        assert_eq!(summary.skipped[0].reason, SessionTimesSkipReason::NotFound);
    }

    /// An open session (`ended_at` still `NULL`) never has an end imposed on
    /// it, even when the candidate carries one — `started_at` still applies.
    #[test]
    fn repair_session_times_never_sets_end_of_an_open_session() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = open_session(&mut conn, ws, proj);
        let now = Timestamp::now().as_microsecond();
        let new_started = now - 1_000_000_000;
        let summary = repair_session_times(
            &mut conn,
            ws,
            proj,
            &[SessionTimesCandidate {
                session_id: sid,
                started_at_us: new_started,
                ended_at_us: Some(now - 999_000_000),
            }],
            now,
            None,
            true,
        )
        .unwrap();
        assert_eq!(summary.repaired.len(), 1, "{summary:?}");
        assert!(summary.repaired[0].end_kept_open);
        assert_eq!(session_times(&conn, sid), (new_started, None));
    }

    /// Negative, zero, inverted, and future times are refused outright —
    /// nothing is written for that candidate.
    #[test]
    fn repair_session_times_refuses_bad_times() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let now = Timestamp::now().as_microsecond();
        let cases = [
            (
                "negative start",
                SessionTimesCandidate {
                    session_id: SessionId::new(),
                    started_at_us: -1,
                    ended_at_us: None,
                },
                SessionTimesSkipReason::InvalidTime,
            ),
            (
                "inverted",
                SessionTimesCandidate {
                    session_id: SessionId::new(),
                    started_at_us: now - 1_000,
                    ended_at_us: Some(now - 2_000),
                },
                SessionTimesSkipReason::InvertedTimes,
            ),
            (
                "future start",
                SessionTimesCandidate {
                    session_id: SessionId::new(),
                    started_at_us: now + 60 * 60 * 1_000_000,
                    ended_at_us: None,
                },
                SessionTimesSkipReason::FutureTime,
            ),
        ];
        for (label, mut candidate, expected_reason) in cases {
            let sid = ended_session(&mut conn, ws, proj);
            candidate.session_id = sid;
            let (original_started, original_ended) = session_times(&conn, sid);
            let summary =
                repair_session_times(&mut conn, ws, proj, &[candidate], now, None, true).unwrap();
            assert!(summary.repaired.is_empty(), "{label}: {summary:?}");
            assert_eq!(summary.skipped[0].reason, expected_reason, "{label}");
            assert_eq!(
                session_times(&conn, sid),
                (original_started, original_ended),
                "{label}: must not write anything"
            );
        }
    }

    /// The core bug-signature guard (B1): a session already correctly dated
    /// by hook capture (its stored `started_at` already sits at or before
    /// the candidate's own end) must NOT be rewritten, even though the
    /// candidate itself is perfectly well-formed — this endpoint repairs the
    /// backfill bug, it is not a generic "set session times" primitive.
    /// Control: a genuinely flattened sibling session (stored `started_at`
    /// AFTER the candidate's end, the import-time symptom) is repaired in
    /// the same batch.
    #[test]
    fn repair_session_times_does_not_touch_an_already_correctly_dated_session() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let correct_sid = SessionId::new();
        let correct_started: i64 = 1_700_000_000_000_000;
        let correct_ended: i64 = 1_700_000_100_000_000; // 100s later
        begin_session(&mut conn, &hook_session(correct_sid, ws, proj, None)).unwrap();
        conn.execute(
            "UPDATE sessions SET started_at = ?1, ended_at = ?2 WHERE id = ?3",
            params![correct_started, correct_ended, &correct_sid.as_bytes()[..]],
        )
        .unwrap();
        // A flattened sibling: real transcript span ends well before its
        // stored `started_at` (the import-time stamp).
        let flattened_sid = ended_session(&mut conn, ws, proj);

        let now = Timestamp::now().as_microsecond();
        // The candidate for the correctly-dated session repeats its own
        // start and nearly (not exactly, to keep this test distinct from the
        // dedicated `Unchanged` one) its own end: if this guard did not
        // exist, the row would still be rewritten to a value it never should
        // have been touched for, while being counted as a "repair" of a
        // session that was never broken.
        let candidate_correct = SessionTimesCandidate {
            session_id: correct_sid,
            started_at_us: correct_started,
            ended_at_us: Some(correct_ended - 1),
        };
        let candidate_flattened = SessionTimesCandidate {
            session_id: flattened_sid,
            started_at_us: now - 1_000_000_000,
            ended_at_us: Some(now - 999_000_000),
        };

        let summary = repair_session_times(
            &mut conn,
            ws,
            proj,
            &[candidate_correct, candidate_flattened],
            now,
            None,
            true,
        )
        .unwrap();

        assert_eq!(summary.repaired.len(), 1, "{summary:?}");
        assert_eq!(
            summary.repaired[0].session_id, flattened_sid,
            "control (flattened session) must be repaired"
        );
        assert_eq!(summary.skipped.len(), 1);
        assert_eq!(summary.skipped[0].session_id, correct_sid);
        assert_eq!(
            summary.skipped[0].reason,
            SessionTimesSkipReason::NotFlattened
        );
        assert_eq!(
            session_times(&conn, correct_sid),
            (correct_started, Some(correct_ended)),
            "a correctly-dated hook-captured session must not be touched"
        );
    }

    /// S2: a candidate that already matches the stored row exactly is
    /// `Unchanged`, not counted as repaired, and issues no `UPDATE` — checked
    /// before the flattened-signature judgement, so an exact repeat is a
    /// no-op regardless of whether the row happens to look flattened.
    #[test]
    fn repair_session_times_skips_a_candidate_identical_to_the_stored_row() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        let started: i64 = 1_700_000_000_000_000;
        let ended: i64 = 1_700_000_100_000_000; // a normal, sane span
        begin_session(&mut conn, &hook_session(sid, ws, proj, None)).unwrap();
        conn.execute(
            "UPDATE sessions SET started_at = ?1, ended_at = ?2 WHERE id = ?3",
            params![started, ended, &sid.as_bytes()[..]],
        )
        .unwrap();
        let now = Timestamp::now().as_microsecond();

        let summary = repair_session_times(
            &mut conn,
            ws,
            proj,
            &[SessionTimesCandidate {
                session_id: sid,
                started_at_us: started,
                ended_at_us: Some(ended),
            }],
            now,
            None,
            true,
        )
        .unwrap();
        assert!(summary.repaired.is_empty(), "{summary:?}");
        assert_eq!(summary.skipped[0].reason, SessionTimesSkipReason::Unchanged);
        assert_eq!(session_times(&conn, sid), (started, Some(ended)));
    }

    /// S3: a closed session whose candidate omits `ended_at_us` (leaving the
    /// stored end alone) must still be refused when its proposed `started_at`
    /// would land after that surviving end — an omitted end must not let a
    /// candidate invert the row by the back door.
    #[test]
    fn repair_session_times_refuses_a_start_past_the_surviving_end() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = SessionId::new();
        let old_started: i64 = 2_000_000_000_000_000; // far in the future of `ended`
        let old_ended: i64 = 1_000_000_000_000_000;
        begin_session(&mut conn, &hook_session(sid, ws, proj, None)).unwrap();
        conn.execute(
            "UPDATE sessions SET started_at = ?1, ended_at = ?2 WHERE id = ?3",
            params![old_started, old_ended, &sid.as_bytes()[..]],
        )
        .unwrap();
        let now = Timestamp::now().as_microsecond();
        // No `ended_at_us`: the stored `ended_at` (1_000_000_000_000_000)
        // survives, but this proposed start sits after it.
        let candidate = SessionTimesCandidate {
            session_id: sid,
            started_at_us: 1_500_000_000_000_000,
            ended_at_us: None,
        };

        let summary =
            repair_session_times(&mut conn, ws, proj, &[candidate], now, None, true).unwrap();
        assert!(summary.repaired.is_empty(), "{summary:?}");
        assert_eq!(
            summary.skipped[0].reason,
            SessionTimesSkipReason::InvertedTimes
        );
        assert_eq!(session_times(&conn, sid), (old_started, Some(old_ended)));
    }

    /// Embeddings are keyed by page_id (PK). Re-storing for the same
    /// page must REPLACE, not duplicate — otherwise `ai-memory embed
    /// --reembed` would multiply rows on each run.
    #[test]
    fn store_embedding_replaces_existing_row() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let pid = upsert_page(&mut conn, &page(ws, proj, "notes/x.md", "body")).unwrap();
        store_embedding(
            &mut conn,
            &pid,
            &vec![0u8; 1536 * 4],
            "test",
            "model-a",
            1536,
        )
        .unwrap();
        store_embedding(
            &mut conn,
            &pid,
            &vec![1u8; 1536 * 4],
            "test",
            "model-b",
            1536,
        )
        .unwrap();

        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM page_embeddings WHERE page_id = ?1",
                params![&pid.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "embedding row must be replaced, not duplicated");

        let model: String = conn
            .query_row(
                "SELECT model FROM page_embeddings WHERE page_id = ?1",
                params![&pid.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(model, "model-b", "latest model metadata wins");
    }

    #[test]
    fn store_embeddings_batches_rows_in_one_call() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let p1 = upsert_page(&mut conn, &page(ws, proj, "notes/a.md", "body a")).unwrap();
        let p2 = upsert_page(&mut conn, &page(ws, proj, "notes/b.md", "body b")).unwrap();

        store_embeddings(
            &mut conn,
            &[
                EmbeddingWrite {
                    page_id: p1,
                    vector_bytes: vec![0u8; 4],
                    provider: "test".into(),
                    model: "model".into(),
                    dim: 1,
                },
                EmbeddingWrite {
                    page_id: p2,
                    vector_bytes: vec![1u8; 4],
                    provider: "test".into(),
                    model: "model".into(),
                    dim: 1,
                },
            ],
        )
        .unwrap();

        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM page_embeddings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn delete_stale_page_embeddings_removes_mismatched_rows() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let p1 = upsert_page(&mut conn, &page(ws, proj, "a.md", "body a")).unwrap();
        let p2 = upsert_page(&mut conn, &page(ws, proj, "b.md", "body b")).unwrap();
        let p3 = upsert_page(&mut conn, &page(ws, other, "c.md", "body c")).unwrap();
        let old = upsert_page(&mut conn, &page(ws, proj, "old.md", "old body")).unwrap();
        let _new = upsert_page(&mut conn, &page(ws, proj, "old.md", "new body")).unwrap();
        store_embedding(
            &mut conn,
            &p1,
            &[0u8; 4],
            "google",
            "models/gemini-embedding-001",
            768,
        )
        .unwrap();
        store_embedding(
            &mut conn,
            &p3,
            &[2u8; 4],
            "google",
            "models/gemini-embedding-001",
            768,
        )
        .unwrap();
        store_embedding(
            &mut conn,
            &p2,
            &[1u8; 4],
            "openai",
            "openai/text-embedding-3-small",
            1536,
        )
        .unwrap();
        store_embedding(
            &mut conn,
            &old,
            &[3u8; 4],
            "openai",
            "openai/text-embedding-3-small",
            1536,
        )
        .unwrap();
        let n = super::delete_stale_page_embeddings(
            &mut conn,
            &ws,
            Some(&proj),
            "openai",
            "openai/text-embedding-3-small",
            1536,
        )
        .unwrap();
        assert_eq!(n, 2);
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM page_embeddings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 2);
        let model: String = conn
            .query_row(
                "SELECT model FROM page_embeddings WHERE page_id = ?1",
                params![&p2.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(model, "openai/text-embedding-3-small");
        let other_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM page_embeddings WHERE page_id = ?1",
                params![&p3.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            other_rows, 1,
            "explicit project purge must not touch siblings"
        );
    }

    #[test]
    fn path_search_text_indexes_slug_and_words() {
        // Both forms: hyphenated slug kept whole, plus split into words.
        assert_eq!(
            path_search_text("notes/foo-bar.md"),
            "notes foo-bar md notes foo bar md"
        );
        assert_eq!(path_search_text("a/b_c.md"), "a b_c md a b c md");
    }

    /// A page is findable by its PATH slug even when the slug appears in
    /// neither the title nor the body — the V17 `path_search` FTS column.
    #[test]
    fn fts_matches_page_by_path_slug_not_in_body() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        // Title + body deliberately avoid the slug words.
        let mut p = page(
            ws,
            proj,
            "notes/followup-bulk-rename-runbook-titles.md",
            "totally unrelated prose about elephants",
        );
        p.title = "Elephants".into();
        upsert_page(&mut conn, &p).unwrap();

        // The slug, as a quoted single token (how prepare_fts5_query renders a
        // hyphenated term), matches via the path_search column.
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages_fts \
                 WHERE pages_fts MATCH ?1",
                params!["\"followup-bulk-rename-runbook-titles\""],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "slug in path must be searchable");

        // A distinct path segment is independently searchable too.
        let seg: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages_fts WHERE pages_fts MATCH 'runbook'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(seg, 1, "path segment token must match");

        // Body words still match (regression: body stays indexed at col 1).
        let body_hit: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages_fts WHERE pages_fts MATCH 'elephants'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(body_hit, 1, "body must remain searchable");
    }

    #[test]
    fn pages_fts_path_migration_preserves_accent_folding() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let mut p = page(ws, proj, "notes/descricao.md", "descrição do projeto");
        p.title = "Descrição".into();
        upsert_page(&mut conn, &p).unwrap();

        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages_fts WHERE pages_fts MATCH 'descricao'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "page FTS should remain accent-insensitive");
    }

    #[test]
    fn pages_fts_update_trigger_ignores_access_counter_updates() {
        let (_tmp, conn, _ws, _proj) = fresh_db();
        let sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'pages_fts_au'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            sql.contains("AFTER UPDATE OF title, body, path_search ON pages"),
            "pages_fts_au must not fire on access_count/last_accessed_at updates: {sql}"
        );
    }

    /// True move: re-stamping a project's workspace_id keeps the same
    /// project_id and carries pages, sessions and observations along —
    /// the whole point of the lossless move. The summary counts must
    /// match what actually moved.
    #[test]
    fn move_project_workspace_restamps_all_domain_rows() {
        use ai_memory_core::ObservationKind;

        let (_tmp, mut conn, src_ws, proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "djalmajr").unwrap();

        // Seed a page, a session and an observation under the source ws.
        let page_id = upsert_page(&mut conn, &page(src_ws, proj, "notes/a.md", "body")).unwrap();
        let sid = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: src_ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        insert_observation(
            &mut conn,
            &NewObservation {
                occurred_at: None,
                session_id: sid,
                workspace_id: src_ws,
                project_id: proj,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "t".into(),
                body: "b".into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
        )
        .unwrap();
        end_session(&mut conn, &sid, None).unwrap();
        crate::session_consolidation::enqueue(&mut conn, src_ws, proj, sid).unwrap();
        conn.execute(
            "INSERT INTO auto_improve_rejections \
             (id, workspace_id, project_id, reason, normalized_fingerprint, summary, created_at) \
             VALUES (?1, ?2, ?3, 'rejected', 'fingerprint', 'summary', 1)",
            params![
                uuid::Uuid::new_v4().as_bytes(),
                src_ws.as_bytes(),
                proj.as_bytes(),
            ],
        )
        .unwrap();
        let managed = crate::workstream::prepare_run(
            &mut conn,
            &crate::PrepareWorkstreamRun {
                scope_by_id: false,
                workspace_id: src_ws,
                project_id: proj,
                repo_fingerprint: "repo".into(),
                worktree_fingerprint: "worktree".into(),
                cwd: "/repo".into(),
                agent: AgentKind::Codex,
                automatic_harness: false,
                available_agents: vec![AgentKind::Codex],
                selection: crate::WorkstreamSelection::Current,
                lease_owner: "test".into(),
            },
            None,
            false,
            false,
        )
        .unwrap();

        let summary = move_project_workspace(&mut conn, &proj, &src_ws, &dst_ws).unwrap();
        assert_eq!(summary.pages_moved, 1);
        assert_eq!(summary.sessions_moved, 1);
        assert_eq!(summary.observations_moved, 1);
        assert_eq!(summary.auto_improve_rejections_moved, 1);
        assert_eq!(summary.session_consolidation_jobs_moved, 1);
        assert_eq!(summary.workstreams_moved, 1);

        // The project_id is unchanged; every row now points at dst_ws.
        // `projects` keys the project by `id`; child tables by `project_id`.
        let count_in = |table: &str, ws: &ai_memory_core::WorkspaceId| -> i64 {
            let id_col = if table == "projects" {
                "id"
            } else {
                "project_id"
            };
            conn.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE {id_col} = ?1 AND workspace_id = ?2"),
                params![&proj.as_bytes()[..], ws.as_bytes()],
                |r| r.get(0),
            )
            .unwrap()
        };
        for table in [
            "projects",
            "pages",
            "sessions",
            "observations",
            "auto_improve_rejections",
            "session_consolidation_jobs",
            "workstreams",
        ] {
            assert_eq!(count_in(table, &dst_ws), 1, "{table} must move to dst ws");
            assert_eq!(count_in(table, &src_ws), 0, "{table} must leave src ws");
        }
        let managed_run_still_attached: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM managed_runs mr \
                 JOIN workstreams w ON w.id = mr.workstream_id \
                 WHERE mr.id = ?1 AND w.workspace_id = ?2 AND w.project_id = ?3",
                params![
                    managed.run_id.as_bytes(),
                    dst_ws.as_bytes(),
                    proj.as_bytes(),
                ],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(managed_run_still_attached, 1);
        // The page keeps its id (embeddings/links follow via page_id).
        let still_there: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages WHERE id = ?1 AND workspace_id = ?2",
                params![&page_id.as_bytes()[..], dst_ws.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(still_there, 1);
    }

    /// Tables that carry the workspace beside the project id must follow a
    /// move too: pending mail on both ends, entities, page feedback, the purge
    /// tombstone and the profile evidence. The other project's side of a
    /// message stays where it is.
    #[test]
    fn move_project_workspace_restamps_the_remaining_workspace_columns() {
        let (_tmp, mut conn, src_ws, proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "djalmajr").unwrap();
        let other = get_or_create_project(&mut conn, &src_ws, "other", None).unwrap();

        let mut with_entity = page(src_ws, proj, "notes/e.md", "body");
        with_entity.entities = vec!["postgres".into()];
        let page_id = upsert_page(&mut conn, &with_entity).unwrap();
        conn.execute(
            "INSERT INTO page_feedback \
             (id, page_id, workspace_id, project_id, kind, salience_after, created_at) \
             VALUES (?1, ?2, ?3, ?4, 'stale', 1.0, 1)",
            params![
                uuid::Uuid::new_v4().as_bytes(),
                &page_id.as_bytes()[..],
                src_ws.as_bytes(),
                proj.as_bytes(),
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO purged_sessions (session_id, workspace_id, project_id, purged_at) \
             VALUES (?1, ?2, ?3, 1)",
            params![
                uuid::Uuid::new_v4().as_bytes(),
                src_ws.as_bytes(),
                proj.as_bytes(),
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO profile_candidates \
             (workspace_id, project_id, source_kind, source_ref, topic_key, category, \
              statement, quote, observed_at, generality) \
             VALUES (?1, ?2, 'page', 'page:_rules/a.md', 'topic', 'workflow', 's', 'q', 1, 'general')",
            params![src_ws.as_bytes(), proj.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO profile_entry_ledger (workspace_id, project_id, path, topic_key, written_at) \
             VALUES (?1, ?2, 'profile/a.md', 'topic', 1)",
            params![src_ws.as_bytes(), proj.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO profile_harvest_marks (workspace_id, project_id) VALUES (?1, ?2)",
            params![src_ws.as_bytes(), proj.as_bytes()],
        )
        .unwrap();
        let message = |from: ProjectId, to: ProjectId| {
            conn.execute(
                "INSERT INTO agent_messages \
                 (id, from_workspace_id, from_project_id, from_agent, \
                  to_workspace_id, to_project_id, body, created_at) \
                 VALUES (?1, ?2, ?3, 'other', ?2, ?4, 'hello', 1)",
                params![
                    uuid::Uuid::new_v4().as_bytes(),
                    src_ws.as_bytes(),
                    from.as_bytes(),
                    to.as_bytes(),
                ],
            )
            .unwrap();
        };
        message(other, proj);
        message(proj, other);

        move_project_workspace(&mut conn, &proj, &src_ws, &dst_ws).unwrap();

        let in_workspace = |table: &str, ws: &ai_memory_core::WorkspaceId| -> i64 {
            conn.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE workspace_id = ?1"),
                params![ws.as_bytes()],
                |r| r.get(0),
            )
            .unwrap()
        };
        for table in [
            "entities",
            "page_feedback",
            "purged_sessions",
            "profile_candidates",
            "profile_entry_ledger",
            "profile_harvest_marks",
        ] {
            assert_eq!(in_workspace(table, &dst_ws), 1, "{table} must follow");
            assert_eq!(in_workspace(table, &src_ws), 0, "{table} must leave");
        }
        let side = |column: &str, ws: &ai_memory_core::WorkspaceId| -> i64 {
            conn.query_row(
                &format!("SELECT COUNT(*) FROM agent_messages WHERE {column} = ?1"),
                params![ws.as_bytes()],
                |r| r.get(0),
            )
            .unwrap()
        };
        // One message is addressed to the moved project, the other sent by it;
        // the `other` project's end of each stays in the source workspace.
        assert_eq!(side("to_workspace_id", &dst_ws), 1);
        assert_eq!(side("from_workspace_id", &dst_ws), 1);
        assert_eq!(side("to_workspace_id", &src_ws), 1);
        assert_eq!(side("from_workspace_id", &src_ws), 1);
    }

    /// The purge tombstone is keyed on `(session, workspace, project)`, so it
    /// has to follow a move or a late event recreates the purged session in
    /// the destination (#387). A session that was never purged is the control.
    #[test]
    fn a_purged_session_stays_purged_after_its_project_moves() {
        let (_tmp, mut conn, src_ws, proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "destination").unwrap();
        let (purged, _) = seed_session(&mut conn, src_ws, proj, "target");
        purge_session(
            &mut conn,
            src_ws,
            proj,
            purged,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();

        move_project_workspace(&mut conn, &proj, &src_ws, &dst_ws).unwrap();

        let err = begin_session(&mut conn, &hook_session(purged, dst_ws, proj, None))
            .expect_err("the purge must survive the move");
        assert!(matches!(err, StoreError::SessionPurged(_)), "got {err:?}");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sessions"), 0);
        begin_session(
            &mut conn,
            &hook_session(SessionId::new(), dst_ws, proj, None),
        )
        .unwrap();
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM sessions"), 1);
    }

    /// A same-named project already in the destination workspace makes the
    /// projects UPDATE collide with UNIQUE(workspace_id, name); the whole
    /// transaction must roll back, leaving the source intact. The admin
    /// layer detects this merge case up front and routes it to copy+purge.
    #[test]
    fn move_project_workspace_rolls_back_on_name_collision() {
        let (_tmp, mut conn, src_ws, proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "djalmajr").unwrap();
        // Destination already holds a project named "scratch".
        get_or_create_project(&mut conn, &dst_ws, "scratch", None).unwrap();
        upsert_page(&mut conn, &page(src_ws, proj, "notes/a.md", "body")).unwrap();

        let err = move_project_workspace(&mut conn, &proj, &src_ws, &dst_ws);
        assert!(err.is_err(), "name collision must fail the move");

        // Source rows untouched after rollback.
        let src_pages: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages WHERE project_id = ?1 AND workspace_id = ?2",
                params![&proj.as_bytes()[..], src_ws.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(src_pages, 1, "rollback must preserve source pages");
    }

    /// A true move re-resolves project-only cross-project edges so the live
    /// graph matches a clean reindex of the same Markdown (#2264). A
    /// `[[infra:notes/target]]` edge resolves against the source page's own
    /// workspace, so after the move it must point at the destination
    /// workspace's `infra`, become unresolved where that project is absent,
    /// and leave explicit (`[[default/infra:…]]`) and bare (`[[notes/local]]`)
    /// edges untouched.
    #[test]
    fn move_project_workspace_rebinds_project_only_cross_project_links() {
        let (_tmp, mut conn, default_ws, scratch) = fresh_db(); // default/scratch
        let infra_default = get_or_create_project(&mut conn, &default_ws, "infra", None).unwrap();
        let other_default = get_or_create_project(&mut conn, &default_ws, "other", None).unwrap();
        let moved_ws = get_or_create_workspace(&mut conn, "moved").unwrap();
        let infra_moved = get_or_create_project(&mut conn, &moved_ws, "infra", None).unwrap();
        // Deliberately no `moved/other`, so that edge goes unresolved on move.

        // Distinct targets, one per infra project, plus a bare local target and
        // an `other` target that only exists in the source workspace.
        let target_default_id = upsert_page(
            &mut conn,
            &page(default_ws, infra_default, "notes/target.md", "d"),
        )
        .unwrap();
        let target_moved_id = upsert_page(
            &mut conn,
            &page(moved_ws, infra_moved, "notes/target.md", "m"),
        )
        .unwrap();
        let local_id =
            upsert_page(&mut conn, &page(default_ws, scratch, "notes/local.md", "l")).unwrap();
        let other_id = upsert_page(
            &mut conn,
            &page(default_ws, other_default, "notes/x.md", "x"),
        )
        .unwrap();

        let tgt = |p: &str| PagePath::new(p).unwrap();
        let mut source = page(default_ws, scratch, "notes/source.md", "source");
        source.links = vec![
            // Implicit cross-project: workspace omitted, resolves to the
            // source's own workspace.
            LinkTarget {
                workspace: None,
                project: Some("infra".into()),
                path: tgt("notes/target.md"),
                relation: None,
            },
            // Explicit workspace-qualified control: must stay on default/infra.
            LinkTarget {
                workspace: Some("default".into()),
                project: Some("infra".into()),
                path: tgt("notes/target.md"),
                relation: None,
            },
            // Bare same-project control: follows the moved page by id.
            LinkTarget {
                workspace: None,
                project: None,
                path: tgt("notes/local.md"),
                relation: None,
            },
            // Implicit cross-project with no destination in the new workspace.
            LinkTarget {
                workspace: None,
                project: Some("other".into()),
                path: tgt("notes/x.md"),
                relation: None,
            },
        ];
        let source_id = upsert_page(&mut conn, &source).unwrap();

        let edge = |conn: &Connection, from: &PageId, pred: &str| -> Option<PageId> {
            conn.query_row(
                &format!("SELECT to_page_id FROM links WHERE from_page_id = ?1 AND {pred}"),
                params![from.as_bytes()],
                |r| r.get::<_, Option<Vec<u8>>>(0),
            )
            .unwrap()
            .map(|b| PageId::from_slice(&b).unwrap())
        };
        let implicit =
            "to_workspace IS NULL AND to_project = 'infra' AND to_path = 'notes/target.md'";
        let explicit =
            "to_workspace = 'default' AND to_project = 'infra' AND to_path = 'notes/target.md'";
        let bare = "to_project IS NULL AND to_path = 'notes/local.md'";
        let dangling = "to_workspace IS NULL AND to_project = 'other' AND to_path = 'notes/x.md'";

        // Before the move everything resolves in the default workspace.
        assert_eq!(edge(&conn, &source_id, implicit), Some(target_default_id));
        assert_eq!(edge(&conn, &source_id, explicit), Some(target_default_id));
        assert_eq!(edge(&conn, &source_id, bare), Some(local_id));
        assert_eq!(edge(&conn, &source_id, dangling), Some(other_id));

        move_project_workspace(&mut conn, &scratch, &default_ws, &moved_ws).unwrap();

        // The implicit edge rebinds to the destination workspace's infra; the
        // `other` edge, absent in `moved`, goes unresolved; explicit and bare
        // edges are unchanged. This matches a clean reindex of the same files.
        assert_eq!(
            edge(&conn, &source_id, implicit),
            Some(target_moved_id),
            "project-only edge must rebind to the destination workspace"
        );
        assert_eq!(
            edge(&conn, &source_id, dangling),
            None,
            "project-only edge absent in the destination must go unresolved"
        );
        assert_eq!(
            edge(&conn, &source_id, explicit),
            Some(target_default_id),
            "explicit workspace-qualified edge must not move"
        );
        assert_eq!(
            edge(&conn, &source_id, bare),
            Some(local_id),
            "bare same-project edge follows its page by id"
        );
    }

    /// A workspace-qualified link naming the moved project follows literal
    /// coordinates after a move, as a clean reindex would (#2692), including
    /// when the observer page lives in a third workspace.
    #[test]
    fn move_project_workspace_rebinds_workspace_qualified_links_naming_moved_project() {
        let (_tmp, mut conn, default_ws, _scratch) = fresh_db();
        let movable =
            get_or_create_project(&mut conn, &default_ws, "movable-fixture", None).unwrap();
        let moved_ws = get_or_create_workspace(&mut conn, "moved").unwrap();
        let third_ws = get_or_create_workspace(&mut conn, "third").unwrap();
        let observer_project =
            get_or_create_project(&mut conn, &third_ws, "observer", None).unwrap();
        let target_id = upsert_page(
            &mut conn,
            &page(default_ws, movable, "notes/target.md", "t"),
        )
        .unwrap();

        let link = |ws: &str| LinkTarget {
            workspace: Some(ws.into()),
            project: Some("movable-fixture".into()),
            path: PagePath::new("notes/target.md").unwrap(),
            relation: None,
        };
        let mut observer = page(third_ws, observer_project, "notes/observer.md", "o");
        observer.links = vec![link("default"), link("moved")];
        let observer_id = upsert_page(&mut conn, &observer).unwrap();

        let edge = |conn: &Connection, ws: &str| -> Option<PageId> {
            conn.query_row(
                "SELECT to_page_id FROM links WHERE from_page_id = ?1 AND to_workspace = ?2",
                params![observer_id.as_bytes(), ws],
                |r| r.get::<_, Option<Vec<u8>>>(0),
            )
            .unwrap()
            .map(|b| PageId::from_slice(&b).unwrap())
        };
        assert_eq!(edge(&conn, "default"), Some(target_id));
        assert_eq!(edge(&conn, "moved"), None);

        move_project_workspace(&mut conn, &movable, &default_ws, &moved_ws).unwrap();

        assert_eq!(
            edge(&conn, "default"),
            None,
            "old-coordinate link must go unresolved"
        );
        assert_eq!(
            edge(&conn, "moved"),
            Some(target_id),
            "new-coordinate link must resolve to the moved page"
        );
    }

    /// A merge re-resolves the links whose literal target it changes, as a
    /// clean reindex of the merged wiki would (#2727): bare links between the
    /// two halves resolve, a link naming the target reaches the page the source
    /// brought, and one naming the removed source, directly or qualified from
    /// another workspace, goes unresolved. A same-named project in another
    /// workspace keeps the links that resolve to it.
    #[test]
    fn merge_project_reresolves_links_naming_either_project() {
        let (_tmp, mut conn, default_ws, observer) = fresh_db();
        let source = get_or_create_project(&mut conn, &default_ws, "source", None).unwrap();
        let target = get_or_create_project(&mut conn, &default_ws, "target", None).unwrap();
        let other_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let other_source = get_or_create_project(&mut conn, &other_ws, "source", None).unwrap();
        let foreign = get_or_create_project(&mut conn, &other_ws, "observer", None).unwrap();
        let link = |workspace: Option<&str>, project: Option<&str>, path: &str| LinkTarget {
            workspace: workspace.map(str::to_owned),
            project: project.map(str::to_owned),
            path: PagePath::new(path).unwrap(),
            relation: None,
        };

        let mut source_page = page(default_ws, source, "notes/source-only.md", "s");
        source_page.links = vec![link(None, None, "notes/target-only.md")];
        let source_id = upsert_page(&mut conn, &source_page).unwrap();
        let mut target_page = page(default_ws, target, "notes/target-only.md", "t");
        target_page.links = vec![link(None, None, "notes/source-only.md")];
        let target_id = upsert_page(&mut conn, &target_page).unwrap();
        let elsewhere_id = upsert_page(
            &mut conn,
            &page(other_ws, other_source, "notes/source-only.md", "e"),
        )
        .unwrap();
        let mut observer_page = page(default_ws, observer, "notes/observer.md", "o");
        observer_page.links = vec![
            link(None, Some("source"), "notes/source-only.md"),
            link(None, Some("target"), "notes/source-only.md"),
        ];
        let observer_id = upsert_page(&mut conn, &observer_page).unwrap();
        let mut foreign_page = page(other_ws, foreign, "notes/foreign.md", "f");
        foreign_page.links = vec![
            link(None, Some("source"), "notes/source-only.md"),
            link(Some("default"), Some("source"), "notes/source-only.md"),
        ];
        let foreign_id = upsert_page(&mut conn, &foreign_page).unwrap();

        let edge = |conn: &Connection, from: PageId, ws: Option<&str>, proj: Option<&str>| {
            conn.query_row(
                "SELECT to_page_id FROM links \
                 WHERE from_page_id = ?1 AND to_workspace IS ?2 AND to_project IS ?3",
                params![from.as_bytes(), ws, proj],
                |r| r.get::<_, Option<Vec<u8>>>(0),
            )
            .unwrap()
            .map(|b| PageId::from_slice(&b).unwrap())
        };
        assert_eq!(edge(&conn, source_id, None, None), None);
        assert_eq!(edge(&conn, target_id, None, None), None);
        assert_eq!(
            edge(&conn, observer_id, None, Some("source")),
            Some(source_id)
        );
        assert_eq!(edge(&conn, observer_id, None, Some("target")), None);
        assert_eq!(
            edge(&conn, foreign_id, None, Some("source")),
            Some(elsewhere_id)
        );
        assert_eq!(
            edge(&conn, foreign_id, Some("default"), Some("source")),
            Some(source_id)
        );

        let plan = vec![MergeProjectPage {
            path: PagePath::new("notes/source-only.md").unwrap(),
            source_page_id: source_id,
            target_page_id: None,
            merged_page: None,
        }];
        merge_project(&mut conn, default_ws, source, target, &plan, true).unwrap();

        assert_eq!(
            edge(&conn, source_id, None, None),
            Some(target_id),
            "a bare link from the source half must reach the target's page"
        );
        assert_eq!(
            edge(&conn, target_id, None, None),
            Some(source_id),
            "a bare link from the target half must reach the page the source brought"
        );
        assert_eq!(
            edge(&conn, observer_id, None, Some("source")),
            None,
            "a link naming the removed source must go unresolved"
        );
        assert_eq!(
            edge(&conn, observer_id, None, Some("target")),
            Some(source_id),
            "a link naming the target must reach the page the source brought"
        );
        assert_eq!(
            edge(&conn, foreign_id, Some("default"), Some("source")),
            None,
            "a qualified link naming the removed source must go unresolved"
        );
        assert_eq!(
            edge(&conn, foreign_id, None, Some("source")),
            Some(elsewhere_id),
            "a link to the same-named project in another workspace must keep its page"
        );
    }

    #[test]
    fn merge_project_preserves_both_page_histories_and_dependent_rows() {
        let (_tmp, mut conn, ws, source) = fresh_db();
        let target = get_or_create_project(&mut conn, &ws, "target", None).unwrap();
        conn.execute(
            "UPDATE projects SET access_mode = 'restricted', profile_contribute = 0, \
             profile_consume = 0 WHERE id = ?1",
            params![source.as_bytes()],
        )
        .unwrap();
        let source_old = upsert_page(
            &mut conn,
            &page(ws, source, "notes/shared.md", "source old"),
        )
        .unwrap();
        let source_latest = upsert_page(
            &mut conn,
            &page(ws, source, "notes/shared.md", "source latest"),
        )
        .unwrap();
        let unique = upsert_page(
            &mut conn,
            &page(ws, source, "notes/source-only.md", "unique"),
        )
        .unwrap();
        let target_latest = upsert_page(
            &mut conn,
            &page(ws, target, "notes/shared.md", "target body"),
        )
        .unwrap();
        let earliest_created: i64 = conn
            .query_row(
                "SELECT min(created_at) FROM pages WHERE id IN (?1, ?2, ?3)",
                params![
                    source_old.as_bytes(),
                    source_latest.as_bytes(),
                    target_latest.as_bytes()
                ],
                |row| row.get(0),
            )
            .unwrap();
        store_embedding(&mut conn, &source_latest, &[1, 2, 3, 4], "test", "m", 1).unwrap();

        let sid = SessionId::new();
        begin_session(&mut conn, &hook_session(sid, ws, source, None)).unwrap();
        insert_observation(
            &mut conn,
            &hook_observation(&hook_session(sid, ws, source, None)),
        )
        .unwrap();
        end_session(&mut conn, &sid, None).unwrap();

        let merged = page(
            ws,
            target,
            "notes/shared.md",
            "target body\n\n<!-- ai-memory:merged-from default/scratch -->\n\nsource latest",
        );
        let plan = vec![
            MergeProjectPage {
                path: PagePath::new("notes/shared.md").unwrap(),
                source_page_id: source_latest,
                target_page_id: Some(target_latest),
                merged_page: Some(merged),
            },
            MergeProjectPage {
                path: PagePath::new("notes/source-only.md").unwrap(),
                source_page_id: unique,
                target_page_id: None,
                merged_page: None,
            },
        ];

        let preview = merge_project(&mut conn, ws, source, target, &plan, false).unwrap();
        assert_eq!(preview.page_versions, 3);
        assert_eq!(preview.sessions, 1);
        assert_eq!(preview.observations, 1);
        assert_eq!(preview.page_conflicts, 1);
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM projects WHERE id = ?1",
                params![source.as_bytes()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            1,
            "preview must roll back"
        );

        let summary = merge_project(&mut conn, ws, source, target, &plan, true).unwrap();
        assert_eq!(summary.page_versions, 3);
        assert_eq!(summary.page_conflicts, 1);
        assert_eq!(summary.sessions, 1);
        assert_eq!(summary.observations, 1);
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM projects WHERE id = ?1",
                params![source.as_bytes()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            0
        );
        let policy: (String, i64, i64) = conn
            .query_row(
                "SELECT access_mode, profile_contribute, profile_consume FROM projects WHERE id = ?1",
                params![target.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(policy, ("restricted".into(), 0, 0));
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM pages WHERE project_id = ?1 AND path = 'notes/shared.md'",
                params![target.as_bytes()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            4,
            "target history, source history and combined head must survive"
        );
        let (body, latest, merged_created): (String, i64, i64) = conn
            .query_row(
                "SELECT body, is_latest, created_at FROM pages WHERE project_id = ?1 \
                 AND path = 'notes/shared.md' ORDER BY updated_at DESC, rowid DESC LIMIT 1",
                params![target.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert!(body.contains("target body"));
        assert!(body.contains("source latest"));
        assert_eq!(latest, 1);
        assert_eq!(merged_created, earliest_created);
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM page_embeddings WHERE page_id = ?1",
                params![source_latest.as_bytes()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            1,
            "embedding follows the unchanged source page id"
        );
        for id in [source_old, source_latest, target_latest] {
            let latest: i64 = conn
                .query_row(
                    "SELECT is_latest FROM pages WHERE id = ?1",
                    params![id.as_bytes()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(latest, 0, "prior versions remain reachable but superseded");
        }
    }

    #[test]
    fn merge_project_refuses_open_sessions_and_foreign_project_ids() {
        let (_tmp, mut conn, ws, source) = fresh_db();
        let target = get_or_create_project(&mut conn, &ws, "target", None).unwrap();
        let sid = SessionId::new();
        begin_session(&mut conn, &hook_session(sid, ws, source, None)).unwrap();
        assert!(matches!(
            merge_project(&mut conn, ws, source, target, &[], true),
            Err(StoreError::ProjectSessionsOpen { count: 1 })
        ));
        end_session(&mut conn, &sid, None).unwrap();

        let source_page =
            upsert_page(&mut conn, &page(ws, source, "notes/Case.md", "source")).unwrap();
        upsert_page(&mut conn, &page(ws, target, "notes/case.md", "target")).unwrap();
        let collision_plan = [MergeProjectPage {
            path: PagePath::new("notes/Case.md").unwrap(),
            source_page_id: source_page,
            target_page_id: None,
            merged_page: None,
        }];
        assert!(matches!(
            merge_project(&mut conn, ws, source, target, &collision_plan, true),
            Err(StoreError::PagePathCollides { .. })
        ));

        let foreign_ws = get_or_create_workspace(&mut conn, "foreign").unwrap();
        let foreign = get_or_create_project(&mut conn, &foreign_ws, "target", None).unwrap();
        assert!(matches!(
            merge_project(&mut conn, ws, source, foreign, &[], true),
            Err(StoreError::NotFound(_))
        ));
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM projects WHERE id = ?1",
                params![source.as_bytes()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            1,
            "a foreign target must move nothing"
        );
    }

    #[test]
    fn merge_project_preserves_colliding_workstreams() {
        let (_tmp, mut conn, ws, source) = fresh_db();
        let target = get_or_create_project(&mut conn, &ws, "target", None).unwrap();
        let now = Timestamp::now().as_microsecond();
        for (id, project) in [
            (uuid::Uuid::now_v7(), source),
            (uuid::Uuid::now_v7(), target),
        ] {
            conn.execute(
                "INSERT INTO workstreams (
                    id, workspace_id, project_id, repo_fingerprint,
                    worktree_fingerprint, name, cwd, created_at, selected_at, updated_at
                 ) VALUES (?1, ?2, ?3, 'repo', 'tree', 'default', '/repo', ?4, ?4, ?4)",
                params![id.as_bytes(), ws.as_bytes(), project.as_bytes(), now],
            )
            .unwrap();
        }

        let summary = merge_project(&mut conn, ws, source, target, &[], true).unwrap();
        assert_eq!(summary.workstreams, 1);
        let names: Vec<String> = conn
            .prepare("SELECT name FROM workstreams WHERE project_id = ?1 ORDER BY name")
            .unwrap()
            .query_map(params![target.as_bytes()], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(names.len(), 2);
        assert_eq!(names[0], "default");
        assert!(
            names[1].starts_with("default-from-"),
            "source collision must receive a deterministic disambiguator: {names:?}"
        );
    }

    #[test]
    fn merge_project_preserves_ingest_keys_recovery_attributes_and_resolves_conflicts() {
        let (_tmp, mut conn, ws, source) = fresh_db();
        let target = get_or_create_project(&mut conn, &ws, "target", None).unwrap();
        let sid_src = SessionId::new();
        begin_session(&mut conn, &hook_session(sid_src, ws, source, None)).unwrap();
        end_session(&mut conn, &sid_src, None).unwrap();
        let sid_dst = SessionId::new();
        begin_session(&mut conn, &hook_session(sid_dst, ws, target, None)).unwrap();
        end_session(&mut conn, &sid_dst, None).unwrap();

        conn.execute(
            "INSERT INTO ingest_keys ( \
                 project_id, key, seen_at, completed_at, session_id, \
                 agent_kind, observation_kind, event_identity, recovery_retained \
             ) VALUES (?1, 'key-src-unique', 100, 200, ?2, 'test-agent', 'user-prompt', 'ident-src', 1)",
            params![source.as_bytes(), sid_src.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ingest_keys ( \
                 project_id, key, seen_at, completed_at, session_id, \
                 agent_kind, observation_kind, event_identity, recovery_retained \
             ) VALUES (?1, 'key-conflict', 150, NULL, ?2, 'test-agent', 'user-prompt', 'ident-src', 1)",
            params![source.as_bytes(), sid_src.as_bytes()],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO ingest_keys ( \
                 project_id, key, seen_at, completed_at, session_id, \
                 agent_kind, observation_kind, event_identity, recovery_retained \
             ) VALUES (?1, 'key-conflict', 120, 180, NULL, NULL, NULL, NULL, 0)",
            params![target.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ingest_keys ( \
                 project_id, key, seen_at, completed_at, session_id, \
                 agent_kind, observation_kind, event_identity, recovery_retained \
             ) VALUES (?1, 'key-dst-unique', 90, 110, ?2, 'test-agent', 'tool-call', 'ident-dst', 0)",
            params![target.as_bytes(), sid_dst.as_bytes()],
        )
        .unwrap();

        merge_project(&mut conn, ws, source, target, &[], true).unwrap();

        let src_keys: u64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ingest_keys WHERE project_id = ?1",
                params![source.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(src_keys, 0);

        type IngestKeyTuple = (
            i64,
            Option<i64>,
            Option<Vec<u8>>,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
        );
        let query_key = |key: &str| -> IngestKeyTuple {
            conn.query_row(
                "SELECT seen_at, completed_at, session_id, agent_kind, observation_kind, \
                        event_identity, recovery_retained \
                 FROM ingest_keys WHERE project_id = ?1 AND key = ?2",
                params![target.as_bytes(), key],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .unwrap()
        };

        let unique = query_key("key-src-unique");
        assert_eq!(unique.0, 100);
        assert_eq!(unique.1, Some(200));
        assert_eq!(unique.2.as_deref(), Some(&sid_src.as_bytes()[..]));
        assert_eq!(unique.3.as_deref(), Some("test-agent"));
        assert_eq!(unique.4.as_deref(), Some("user-prompt"));
        assert_eq!(unique.5.as_deref(), Some("ident-src"));
        assert_eq!(unique.6, 1);

        let conflict = query_key("key-conflict");
        assert_eq!(conflict.0, 150);
        assert_eq!(conflict.1, Some(180));
        assert_eq!(conflict.2.as_deref(), Some(&sid_src.as_bytes()[..]));
        assert_eq!(conflict.3.as_deref(), Some("test-agent"));
        assert_eq!(conflict.4.as_deref(), Some("user-prompt"));
        assert_eq!(conflict.5.as_deref(), Some("ident-src"));
        assert_eq!(conflict.6, 1);

        let dst_unique = query_key("key-dst-unique");
        assert_eq!(dst_unique.0, 90);
        assert_eq!(dst_unique.1, Some(110));
        assert_eq!(dst_unique.2.as_deref(), Some(&sid_dst.as_bytes()[..]));
        assert_eq!(dst_unique.3.as_deref(), Some("test-agent"));
        assert_eq!(dst_unique.4.as_deref(), Some("tool-call"));
        assert_eq!(dst_unique.5.as_deref(), Some("ident-dst"));
        assert_eq!(dst_unique.6, 0);
    }

    /// Seed one session in `(ws, proj)` with everything `move_session`
    /// re-stamps: two observations, one handoff it produced, one completed
    /// consolidation job, one auto-improve run, one scheduler claim, and two
    /// versions of its `sessions/<id>.md` page. Returns the session id.
    fn seed_movable_session(conn: &mut Connection, ws: WorkspaceId, proj: ProjectId) -> SessionId {
        use ai_memory_core::ObservationKind;

        let sid = SessionId::new();
        begin_session(
            conn,
            &NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: Some("/repo/src".into()),
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        for n in 0..2 {
            insert_observation(
                conn,
                &NewObservation {
                    occurred_at: None,
                    session_id: sid,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: format!("movable-obs-{n}"),
                    body: "zebra token body".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
            )
            .unwrap();
        }
        end_session(conn, &sid, None).unwrap();
        insert_handoff(
            conn,
            &NewHandoff {
                workspace_id: ws,
                project_id: proj,
                from_session_id: Some(sid),
                from_agent: AgentKind::ClaudeCode,
                to_agent: None,
                cwd: None,
                summary: "handoff from the movable session".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();
        assert!(crate::session_consolidation::enqueue(conn, ws, proj, sid).unwrap());
        conn.execute(
            "UPDATE session_consolidation_jobs SET state = 'completed', completed_at = 1 \
             WHERE session_id = ?1",
            params![sid.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO auto_improve_runs \
             (id, workspace_id, project_id, session_id, proposal_actor_json, created_at) \
             VALUES (?1, ?2, ?3, ?4, '{}', 1)",
            params![
                uuid::Uuid::new_v4().as_bytes(),
                ws.as_bytes(),
                proj.as_bytes(),
                sid.as_bytes()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO auto_improve_scheduler_claims \
             (workspace_id, project_id, session_id, claimed_at) VALUES (?1, ?2, ?3, 1)",
            params![ws.as_bytes(), proj.as_bytes(), sid.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO profile_candidates \
             (workspace_id, project_id, source_kind, source_ref, topic_key, category, \
              statement, quote, observed_at, generality) \
             VALUES (?1, ?2, 'prompt', ?3, 'topic', 'workflow', 'statement', 'quote', 1, 'general')",
            params![ws.as_bytes(), proj.as_bytes(), format!("session:{sid}")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ingest_keys (project_id, key, seen_at, completed_at, session_id) \
             VALUES (?1, ?2, 1, 1, ?3)",
            params![proj.as_bytes(), format!("key-{sid}"), sid.as_bytes()],
        )
        .unwrap();
        let path = format!("sessions/{sid}.md");
        upsert_page(conn, &page(ws, proj, &path, "first version")).unwrap();
        upsert_page(conn, &page(ws, proj, &path, "second version")).unwrap();
        sid
    }

    /// Rows of `table` keyed to `sid` (via `session_col`) that sit in the
    /// given scope.
    fn session_rows_in_scope(
        conn: &Connection,
        table: &str,
        session_col: &str,
        sid: SessionId,
        ws: WorkspaceId,
        proj: ProjectId,
    ) -> i64 {
        conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM {table} \
                 WHERE {session_col} = ?1 AND workspace_id = ?2 AND project_id = ?3"
            ),
            params![sid.as_bytes(), ws.as_bytes(), proj.as_bytes()],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// `(all versions, latest versions)` of the session page in a scope.
    fn session_page_versions(
        conn: &Connection,
        sid: SessionId,
        ws: WorkspaceId,
        proj: ProjectId,
    ) -> (i64, i64) {
        let path = format!("sessions/{sid}.md");
        conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(is_latest), 0) FROM pages \
             WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3",
            params![ws.as_bytes(), proj.as_bytes(), path],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }

    /// Observations of `sid` reachable through FTS in a scope, i.e. what a
    /// scoped search would return after the move.
    fn fts_hits_in_scope(
        conn: &Connection,
        sid: SessionId,
        ws: WorkspaceId,
        proj: ProjectId,
    ) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM observations_fts \
             JOIN observations ON observations.rowid = observations_fts.rowid \
             WHERE observations_fts MATCH 'zebra' \
               AND observations.session_id = ?1 \
               AND observations.workspace_id = ?2 AND observations.project_id = ?3",
            params![sid.as_bytes(), ws.as_bytes(), proj.as_bytes()],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// The `(table, session column)` pairs `move_session` re-stamps besides
    /// `sessions` and `pages`.
    const MOVE_SESSION_CHILD_TABLES: [(&str, &str); 5] = [
        ("observations", "session_id"),
        ("handoffs", "from_session_id"),
        ("session_consolidation_jobs", "session_id"),
        ("auto_improve_runs", "session_id"),
        ("auto_improve_scheduler_claims", "session_id"),
    ];

    fn assert_session_bundle_in_scope(
        conn: &Connection,
        sid: SessionId,
        here: (WorkspaceId, ProjectId),
        gone: (WorkspaceId, ProjectId),
    ) {
        assert_eq!(
            session_rows_in_scope(conn, "sessions", "id", sid, here.0, here.1),
            1
        );
        assert_eq!(
            session_rows_in_scope(conn, "sessions", "id", sid, gone.0, gone.1),
            0
        );
        for (table, col) in MOVE_SESSION_CHILD_TABLES {
            let expected = if table == "observations" { 2 } else { 1 };
            assert_eq!(
                session_rows_in_scope(conn, table, col, sid, here.0, here.1),
                expected,
                "{table} rows must sit in the expected scope"
            );
            assert_eq!(
                session_rows_in_scope(conn, table, col, sid, gone.0, gone.1),
                0,
                "{table} rows must not sit in the other scope"
            );
        }
        let candidate_here: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM profile_candidates \
                 WHERE workspace_id = ?1 AND project_id = ?2 \
                   AND source_kind = 'prompt' AND source_ref = ?3",
                params![
                    here.0.as_bytes(),
                    here.1.as_bytes(),
                    format!("session:{sid}")
                ],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            candidate_here, 1,
            "profile_candidates must sit in the expected scope"
        );
        let candidate_gone: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM profile_candidates \
                 WHERE workspace_id = ?1 AND project_id = ?2 \
                   AND source_kind = 'prompt' AND source_ref = ?3",
                params![
                    gone.0.as_bytes(),
                    gone.1.as_bytes(),
                    format!("session:{sid}")
                ],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            candidate_gone, 0,
            "profile_candidates must not sit in the other scope"
        );

        let ingest_here: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ingest_keys WHERE project_id = ?1 AND session_id = ?2",
                params![here.1.as_bytes(), sid.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            ingest_here, 1,
            "ingest_keys must sit in the expected project"
        );
        if here.1 != gone.1 {
            let ingest_gone: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM ingest_keys WHERE project_id = ?1 AND session_id = ?2",
                    params![gone.1.as_bytes(), sid.as_bytes()],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                ingest_gone, 0,
                "ingest_keys must not sit in the other project"
            );
        }
    }

    #[test]
    fn move_session_dry_run_reports_counts_and_changes_nothing() {
        let (_tmp, mut conn, src_ws, src_proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let dst_proj = get_or_create_project(&mut conn, &dst_ws, "target", None).unwrap();
        let sid = seed_movable_session(&mut conn, src_ws, src_proj);

        let summary = move_session(
            &mut conn,
            sid,
            dst_ws,
            dst_proj,
            PagesMode::Move,
            None,
            false,
        )
        .unwrap();
        assert!(summary.session_moved);
        assert_eq!(summary.observations, 2);
        assert_eq!(summary.handoffs, 1);
        assert_eq!(summary.consolidation_jobs, 1);
        assert_eq!(summary.auto_improve_runs, 1);
        assert_eq!(summary.auto_improve_claims, 1);
        assert_eq!(summary.page_versions_moved, 2);
        assert_eq!(summary.pages_regenerated, 0);
        assert_eq!(
            summary.page_path.as_deref(),
            Some(format!("sessions/{sid}.md").as_str())
        );
        assert_eq!(summary.from_workspace, src_ws);
        assert_eq!(summary.from_project, src_proj);
        assert_eq!(summary.to_workspace, dst_ws);
        assert_eq!(summary.to_project, dst_proj);
        assert_eq!(summary.cwd.as_deref(), Some("/repo/src"));

        // Rolled back: everything still lives in the source scope.
        assert_session_bundle_in_scope(&conn, sid, (src_ws, src_proj), (dst_ws, dst_proj));
        assert_eq!(session_page_versions(&conn, sid, src_ws, src_proj), (2, 1));
        assert_eq!(session_page_versions(&conn, sid, dst_ws, dst_proj), (0, 0));
        assert_eq!(fts_hits_in_scope(&conn, sid, src_ws, src_proj), 2);
        let audited: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE op = 'move_session'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(audited, 0, "dry run must not leave an audit row");
    }

    #[test]
    fn move_session_restamps_dependent_rows_and_page_versions() {
        let (_tmp, mut conn, src_ws, src_proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let dst_proj = get_or_create_project(&mut conn, &dst_ws, "target", None).unwrap();
        let sid = seed_movable_session(&mut conn, src_ws, src_proj);
        point_summary_at_latest(&mut conn, sid, src_ws, src_proj);
        let pointer = summary_page_id(&conn, sid);

        let summary = move_session(
            &mut conn,
            sid,
            dst_ws,
            dst_proj,
            PagesMode::Move,
            None,
            true,
        )
        .unwrap();
        assert!(summary.session_moved);
        assert_eq!(summary.observations, 2);
        assert_eq!(summary.page_versions_moved, 2);
        assert_eq!(summary.pages_regenerated, 0);
        assert_eq!(summary.page_versions_in_target, 2);
        // The page kept its id, so the pointer is still right.
        assert_eq!(summary_page_id(&conn, sid), pointer);

        assert_session_bundle_in_scope(&conn, sid, (dst_ws, dst_proj), (src_ws, src_proj));
        // Both versions moved and the supersession chain kept exactly one latest.
        assert_eq!(session_page_versions(&conn, sid, dst_ws, dst_proj), (2, 1));
        assert_eq!(session_page_versions(&conn, sid, src_ws, src_proj), (0, 0));
        // The FTS index followed the observations into the new scope.
        assert_eq!(fts_hits_in_scope(&conn, sid, dst_ws, dst_proj), 2);
        assert_eq!(fts_hits_in_scope(&conn, sid, src_ws, src_proj), 0);
        // cwd is historical truth and stays put.
        let cwd: Option<String> = conn
            .query_row(
                "SELECT cwd FROM sessions WHERE id = ?1",
                params![sid.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cwd.as_deref(), Some("/repo/src"));
        let audited: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM audit_log \
                 WHERE op = 'move_session' AND workspace_id = ?1 AND project_id = ?2",
                params![dst_ws.as_bytes(), dst_proj.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(audited, 1);
    }

    #[test]
    fn move_session_rejects_page_path_taken_in_target_and_rolls_back() {
        let (_tmp, mut conn, src_ws, src_proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let dst_proj = get_or_create_project(&mut conn, &dst_ws, "target", None).unwrap();
        let sid = seed_movable_session(&mut conn, src_ws, src_proj);
        let path = format!("sessions/{sid}.md");
        upsert_page(&mut conn, &page(dst_ws, dst_proj, &path, "already here")).unwrap();

        let err = move_session(
            &mut conn,
            sid,
            dst_ws,
            dst_proj,
            PagesMode::Move,
            None,
            true,
        )
        .expect_err("latest page at the same path in the target must block the move");
        assert!(
            matches!(&err, StoreError::PagePathTaken { path: p } if *p == path),
            "unexpected error: {err:?}"
        );
        // Nothing moved: the session rows were re-stamped inside the same
        // transaction and must have rolled back with the page check.
        assert_session_bundle_in_scope(&conn, sid, (src_ws, src_proj), (dst_ws, dst_proj));
        assert_eq!(session_page_versions(&conn, sid, src_ws, src_proj), (2, 1));
        assert_eq!(session_page_versions(&conn, sid, dst_ws, dst_proj), (1, 1));
    }

    #[test]
    fn move_session_regenerate_retires_source_page_and_moves_rows() {
        let (_tmp, mut conn, src_ws, src_proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let dst_proj = get_or_create_project(&mut conn, &dst_ws, "target", None).unwrap();
        let sid = seed_movable_session(&mut conn, src_ws, src_proj);
        // A latest page at the path in the target is fine under Regenerate.
        let path = format!("sessions/{sid}.md");
        upsert_page(&mut conn, &page(dst_ws, dst_proj, &path, "already here")).unwrap();
        // The session points at its (source) latest page, as consolidation
        // leaves it.
        point_summary_at_latest(&mut conn, sid, src_ws, src_proj);

        let summary = move_session(
            &mut conn,
            sid,
            dst_ws,
            dst_proj,
            PagesMode::Regenerate,
            None,
            true,
        )
        .unwrap();
        assert!(summary.session_moved);
        assert_eq!(summary.page_versions_moved, 0);
        assert_eq!(summary.pages_regenerated, 1);
        assert_eq!(summary.page_path.as_deref(), Some(path.as_str()));

        assert_session_bundle_in_scope(&conn, sid, (dst_ws, dst_proj), (src_ws, src_proj));
        // Source versions stay where they are, none of them latest anymore,
        // and the session no longer points at the retired page.
        assert_eq!(session_page_versions(&conn, sid, src_ws, src_proj), (2, 0));
        assert_eq!(session_page_versions(&conn, sid, dst_ws, dst_proj), (1, 1));
        assert_eq!(summary_page_id(&conn, sid), None);
    }

    /// Point `sessions.summary_page_id` at the session's latest page in a
    /// scope, the way the session-end path does.
    fn point_summary_at_latest(
        conn: &mut Connection,
        sid: SessionId,
        ws: WorkspaceId,
        proj: ProjectId,
    ) {
        let path = format!("sessions/{sid}.md");
        conn.execute(
            "UPDATE sessions SET summary_page_id = ( \
                 SELECT id FROM pages \
                 WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND is_latest = 1) \
             WHERE id = ?4",
            params![ws.as_bytes(), proj.as_bytes(), path, sid.as_bytes()],
        )
        .unwrap();
        assert!(summary_page_id(conn, sid).is_some());
    }

    fn summary_page_id(conn: &Connection, sid: SessionId) -> Option<Vec<u8>> {
        conn.query_row(
            "SELECT summary_page_id FROM sessions WHERE id = ?1",
            params![sid.as_bytes()],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn move_session_without_page_reports_no_page_path() {
        let (_tmp, mut conn, src_ws, src_proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let dst_proj = get_or_create_project(&mut conn, &dst_ws, "target", None).unwrap();
        let sid = seed_movable_session(&mut conn, src_ws, src_proj);
        conn.execute(
            "DELETE FROM pages WHERE workspace_id = ?1 AND project_id = ?2",
            params![src_ws.as_bytes(), src_proj.as_bytes()],
        )
        .unwrap();

        let summary = move_session(
            &mut conn,
            sid,
            dst_ws,
            dst_proj,
            PagesMode::Move,
            None,
            true,
        )
        .unwrap();
        assert!(summary.session_moved);
        assert_eq!(summary.page_versions_moved, 0);
        assert_eq!(summary.pages_regenerated, 0);
        assert_eq!(summary.page_path, None);
        assert_eq!(summary.page_versions_in_target, 0);
    }

    #[test]
    fn move_session_unknown_session_is_not_found() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let err = move_session(
            &mut conn,
            SessionId::new(),
            ws,
            proj,
            PagesMode::Move,
            None,
            true,
        )
        .expect_err("unknown session must not succeed");
        assert!(
            matches!(err, StoreError::NotFound(_)),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn move_session_unknown_target_project_is_not_found() {
        let (_tmp, mut conn, src_ws, src_proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let sid = seed_movable_session(&mut conn, src_ws, src_proj);

        // A project id that exists, but not in the requested workspace: the
        // pairing triggers only guard INSERT, so the op must refuse it itself.
        let err = move_session(
            &mut conn,
            sid,
            dst_ws,
            src_proj,
            PagesMode::Move,
            None,
            true,
        )
        .expect_err("target project outside the target workspace must be refused");
        assert!(
            matches!(err, StoreError::NotFound(_)),
            "unexpected error: {err:?}"
        );
        assert_session_bundle_in_scope(&conn, sid, (src_ws, src_proj), (dst_ws, src_proj));
    }

    /// Same scope, nothing stray: a re-home with every count at zero, not
    /// an error (the audit row is still written).
    #[test]
    fn move_session_same_scope_with_nothing_stray_reports_zero_counts() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let sid = seed_movable_session(&mut conn, ws, proj);

        let summary = move_session(&mut conn, sid, ws, proj, PagesMode::Move, None, true).unwrap();
        assert!(!summary.session_moved);
        assert_eq!(summary.observations, 0);
        assert_eq!(summary.handoffs, 0);
        assert_eq!(summary.consolidation_jobs, 0);
        assert_eq!(summary.auto_improve_runs, 0);
        assert_eq!(summary.auto_improve_claims, 0);
        assert_eq!(summary.page_versions_moved, 0);
        assert_eq!(summary.pages_regenerated, 0);
        assert_eq!(summary.page_path, None);
        assert_eq!(summary.from_workspace, ws);
        assert_eq!(summary.to_project, proj);
        assert_eq!(summary.cwd.as_deref(), Some("/repo/src"));
        assert_session_bundle_in_scope(&conn, sid, (ws, proj), (WorkspaceId::new(), proj));
        assert_eq!(session_page_versions(&conn, sid, ws, proj), (2, 1));
        let audited: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE op = 'move_session'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(audited, 1);
    }

    /// Insert `n` observations of `sid` stamped into `(ws, proj)` directly,
    /// the way mid-session routing before the sticky mode scattered events
    /// into phantom projects.
    fn scatter_observations(
        conn: &mut Connection,
        sid: SessionId,
        ws: WorkspaceId,
        proj: ProjectId,
        n: usize,
    ) {
        use ai_memory_core::ObservationKind;
        for i in 0..n {
            insert_observation(
                conn,
                &NewObservation {
                    occurred_at: None,
                    session_id: sid,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::PostToolUse,
                    extension: None,
                    source_event: None,
                    title: format!("stray-obs-{i}"),
                    body: "zebra token body".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
            )
            .unwrap();
        }
    }

    /// A move gathers dependent rows by session id alone, so it drains every
    /// scope they landed in — including projects the caller never named. That
    /// is deliberate, but it is not cleanly reversible, so the dry run has to
    /// say which scopes it is about to empty before anything is committed.
    #[test]
    fn move_session_dry_run_names_every_scope_it_will_drain() {
        let (_tmp, mut conn, ws, target) = fresh_db();
        let unnamed_a = get_or_create_project(&mut conn, &ws, "scratchpad", None).unwrap();
        let unnamed_b = get_or_create_project(&mut conn, &ws, "tmp", None).unwrap();
        let sid = seed_movable_session(&mut conn, ws, target);
        scatter_observations(&mut conn, sid, ws, unnamed_a, 3);
        scatter_observations(&mut conn, sid, ws, unnamed_b, 1);

        // Dry run: nothing is written, but the report must already name both
        // scopes it would empty.
        let summary =
            move_session(&mut conn, sid, ws, target, PagesMode::Move, None, false).unwrap();

        let named: Vec<(String, u64)> = summary
            .source_scopes
            .iter()
            .map(|s| (s.project_name.clone(), s.observations))
            .collect();
        assert_eq!(
            named,
            vec![("scratchpad".to_string(), 3), ("tmp".to_string(), 1)],
            "both drained scopes must be named, largest first"
        );
        assert!(
            summary.source_scopes.iter().all(|s| s.workspace_id == ws),
            "each entry carries its resolved scope ids"
        );
        // The dry run really was a dry run.
        assert_eq!(
            session_rows_in_scope(&conn, "observations", "session_id", sid, ws, unnamed_a),
            3
        );

        // The destination itself is never listed as a scope to drain.
        let confirmed =
            move_session(&mut conn, sid, ws, target, PagesMode::Move, None, true).unwrap();
        assert_eq!(confirmed.observations, 4);
        let after = move_session(&mut conn, sid, ws, target, PagesMode::Move, None, false).unwrap();
        assert!(
            after.source_scopes.is_empty(),
            "with everything in the destination there is nothing left to drain"
        );
    }

    /// The phantom-bucket case: the session row already sits in the target,
    /// some of its observations landed in another scope. Moving the session
    /// to its own scope re-homes those rows and reports the real counts.
    #[test]
    fn move_session_rehomes_stray_rows_when_session_row_already_in_target() {
        let (_tmp, mut conn, ws, target) = fresh_db();
        let stray = get_or_create_project(&mut conn, &ws, "tmp", None).unwrap();
        // Session (row, 2 observations, handoff, job, run, claim, page) in T.
        let sid = seed_movable_session(&mut conn, ws, target);
        // 3 observations of the same session stamped into S.
        scatter_observations(&mut conn, sid, ws, stray, 3);
        assert_eq!(
            session_rows_in_scope(&conn, "observations", "session_id", sid, ws, stray),
            3
        );

        // Dry run: same counts, nothing changes.
        let summary =
            move_session(&mut conn, sid, ws, target, PagesMode::Move, None, false).unwrap();
        assert!(!summary.session_moved);
        assert_eq!(summary.observations, 3);
        assert_eq!(
            session_rows_in_scope(&conn, "observations", "session_id", sid, ws, stray),
            3
        );

        let summary =
            move_session(&mut conn, sid, ws, target, PagesMode::Move, None, true).unwrap();
        assert!(!summary.session_moved, "the row was already in the target");
        assert_eq!(summary.observations, 3, "only the stray rows are counted");
        assert_eq!(summary.handoffs, 0);
        assert_eq!(summary.consolidation_jobs, 0);
        assert_eq!(summary.auto_improve_runs, 0);
        assert_eq!(summary.auto_improve_claims, 0);
        assert_eq!(summary.page_versions_moved, 0);
        assert_eq!(summary.pages_regenerated, 0);
        assert_eq!(
            summary.page_path, None,
            "the page already sits in the target"
        );
        assert_eq!(summary.page_versions_in_target, 2);
        assert_eq!(summary.from_project, target);
        assert_eq!(summary.to_project, target);

        assert_eq!(
            session_rows_in_scope(&conn, "observations", "session_id", sid, ws, target),
            5
        );
        assert_eq!(
            session_rows_in_scope(&conn, "observations", "session_id", sid, ws, stray),
            0
        );
        assert_eq!(fts_hits_in_scope(&conn, sid, ws, target), 5);
        assert_eq!(fts_hits_in_scope(&conn, sid, ws, stray), 0);
        assert_eq!(
            session_rows_in_scope(&conn, "sessions", "id", sid, ws, target),
            1
        );
        assert_eq!(session_page_versions(&conn, sid, ws, target), (2, 1));
    }

    /// A re-home also gathers the session page when its rows lie outside the
    /// target: moved under `Move` (collision rule against the target),
    /// retired under `Regenerate`.
    #[test]
    fn move_session_rehome_handles_page_rows_outside_target() {
        let (_tmp, mut conn, ws, target) = fresh_db();
        let stray = get_or_create_project(&mut conn, &ws, "tmp", None).unwrap();
        let sid = seed_movable_session(&mut conn, ws, target);
        let path = format!("sessions/{sid}.md");
        // Park the page in the stray scope: nothing at the path in T.
        conn.execute(
            "UPDATE pages SET workspace_id = ?1, project_id = ?2 WHERE path = ?3",
            params![ws.as_bytes(), stray.as_bytes(), path],
        )
        .unwrap();
        assert_eq!(session_page_versions(&conn, sid, ws, target), (0, 0));
        assert_eq!(session_page_versions(&conn, sid, ws, stray), (2, 1));

        let summary =
            move_session(&mut conn, sid, ws, target, PagesMode::Move, None, true).unwrap();
        assert!(!summary.session_moved);
        assert_eq!(summary.observations, 0);
        assert_eq!(summary.page_versions_moved, 2);
        assert_eq!(summary.page_path.as_deref(), Some(path.as_str()));
        assert_eq!(session_page_versions(&conn, sid, ws, target), (2, 1));
        assert_eq!(session_page_versions(&conn, sid, ws, stray), (0, 0));

        // Stray latest AND a latest in the target: Move collides, Regenerate
        // retires the stray one and leaves the target's page alone.
        upsert_page(&mut conn, &page(ws, stray, &path, "stray again")).unwrap();
        let err = move_session(&mut conn, sid, ws, target, PagesMode::Move, None, true)
            .expect_err("a latest page at the path in the target must block the page move");
        assert!(
            matches!(&err, StoreError::PagePathTaken { path: p } if *p == path),
            "unexpected error: {err:?}"
        );
        assert_eq!(session_page_versions(&conn, sid, ws, stray), (1, 1));
        let summary = move_session(
            &mut conn,
            sid,
            ws,
            target,
            PagesMode::Regenerate,
            None,
            true,
        )
        .unwrap();
        assert_eq!(summary.pages_regenerated, 1);
        assert_eq!(summary.page_versions_moved, 0);
        assert_eq!(session_page_versions(&conn, sid, ws, stray), (1, 0));
        assert_eq!(session_page_versions(&conn, sid, ws, target), (2, 1));
    }

    #[test]
    fn move_session_restamps_profile_candidates_and_ingest_keys() {
        let (_tmp, mut conn, src_ws, src_proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let dst_proj = get_or_create_project(&mut conn, &dst_ws, "target", None).unwrap();

        let (moved_sid, _) = seed_session(&mut conn, src_ws, src_proj, "moved");
        let (sibling_sid, _) = seed_session(&mut conn, src_ws, src_proj, "sibling");

        let insert_candidate =
            |ws: WorkspaceId, proj: ProjectId, kind: &str, source_ref: &str, topic: &str| {
                conn.execute(
                    "INSERT INTO profile_candidates \
                     (workspace_id, project_id, source_kind, source_ref, topic_key, category, \
                      statement, quote, observed_at, generality) \
                     VALUES (?1, ?2, ?3, ?4, ?5, 'workflow', 'statement', 'quote', 1, 'general')",
                    params![ws.as_bytes(), proj.as_bytes(), kind, source_ref, topic],
                )
                .unwrap();
            };

        insert_candidate(
            src_ws,
            src_proj,
            "prompt",
            &format!("session:{moved_sid}"),
            "topic1",
        );
        insert_candidate(
            src_ws,
            src_proj,
            "prompt",
            &format!("session:{sibling_sid}"),
            "topic1",
        );
        insert_candidate(src_ws, src_proj, "page", "page:_rules/keep.md", "topic1");

        let insert_ingest_key = |proj: ProjectId, key: &str, sid: Option<SessionId>| {
            conn.execute(
                "INSERT INTO ingest_keys (project_id, key, seen_at, completed_at, session_id) \
                 VALUES (?1, ?2, 1, 1, ?3)",
                params![
                    proj.as_bytes(),
                    key,
                    sid.as_ref().map(|s| &s.as_bytes()[..])
                ],
            )
            .unwrap();
        };

        insert_ingest_key(src_proj, "key-moved", Some(moved_sid));
        insert_ingest_key(src_proj, "key-sibling", Some(sibling_sid));
        insert_ingest_key(src_proj, "key-unattached", None);

        // Move `moved_sid` from src to dst.
        let summary = move_session(
            &mut conn,
            moved_sid,
            dst_ws,
            dst_proj,
            PagesMode::Move,
            None,
            true,
        )
        .unwrap();
        assert!(summary.session_moved);

        // Verify `moved_sid` candidate moved to (dst_ws, dst_proj).
        let moved_candidate_in_dst: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM profile_candidates \
                 WHERE workspace_id = ?1 AND project_id = ?2 \
                   AND source_kind = 'prompt' AND source_ref = ?3",
                params![
                    dst_ws.as_bytes(),
                    dst_proj.as_bytes(),
                    format!("session:{moved_sid}")
                ],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(moved_candidate_in_dst, 1);

        let moved_candidate_in_src: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM profile_candidates \
                 WHERE workspace_id = ?1 AND project_id = ?2 \
                   AND source_kind = 'prompt' AND source_ref = ?3",
                params![
                    src_ws.as_bytes(),
                    src_proj.as_bytes(),
                    format!("session:{moved_sid}")
                ],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(moved_candidate_in_src, 0);

        // Verify sibling and page candidates stayed in (src_ws, src_proj).
        let sibling_candidate_in_src: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM profile_candidates \
                 WHERE workspace_id = ?1 AND project_id = ?2 \
                   AND source_kind = 'prompt' AND source_ref = ?3",
                params![
                    src_ws.as_bytes(),
                    src_proj.as_bytes(),
                    format!("session:{sibling_sid}")
                ],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sibling_candidate_in_src, 1);

        let page_candidate_in_src: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM profile_candidates \
                 WHERE workspace_id = ?1 AND project_id = ?2 \
                   AND source_kind = 'page' AND source_ref = 'page:_rules/keep.md'",
                params![src_ws.as_bytes(), src_proj.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(page_candidate_in_src, 1);

        // Verify ingest keys: moved key sits in dst_proj, sibling and unattached in src_proj.
        let moved_key_in_dst: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ingest_keys WHERE project_id = ?1 AND key = 'key-moved'",
                params![dst_proj.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(moved_key_in_dst, 1);

        let moved_key_in_src: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ingest_keys WHERE project_id = ?1 AND key = 'key-moved'",
                params![src_proj.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(moved_key_in_src, 0);

        let sibling_key_in_src: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ingest_keys WHERE project_id = ?1 AND key = 'key-sibling'",
                params![src_proj.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sibling_key_in_src, 1);

        let unattached_key_in_src: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ingest_keys WHERE project_id = ?1 AND key = 'key-unattached'",
                params![src_proj.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unattached_key_in_src, 1);

        // Now purge src_proj: because moved_sid's candidate and ingest key
        // were re-stamped to dst_proj, they MUST survive the purge cascade.
        purge_project(
            &mut conn,
            &src_ws,
            &src_proj,
            "default/source",
            None,
            false,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();

        let dst_candidates_after_purge: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM profile_candidates \
                 WHERE workspace_id = ?1 AND project_id = ?2",
                params![dst_ws.as_bytes(), dst_proj.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            dst_candidates_after_purge, 1,
            "moved session's profile candidate must survive source project purge"
        );

        let dst_ingest_keys_after_purge: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ingest_keys WHERE project_id = ?1",
                params![dst_proj.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            dst_ingest_keys_after_purge, 1,
            "moved session's ingest key must survive source project purge"
        );
    }

    #[test]
    fn move_session_handles_duplicate_candidate_and_ingest_key_conflicts() {
        let (_tmp, mut conn, src_ws, src_proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let dst_proj = get_or_create_project(&mut conn, &dst_ws, "target", None).unwrap();

        let (sid, _) = seed_session(&mut conn, src_ws, src_proj, "conflict-test");

        // Seed duplicate candidate in both src and dst with same topic_key
        conn.execute(
            "INSERT INTO profile_candidates \
             (workspace_id, project_id, source_kind, source_ref, topic_key, category, \
              statement, quote, observed_at, generality) \
             VALUES (?1, ?2, 'prompt', ?3, 'duptopic', 'workflow', 'stmt1', 'quote1', 1, 'general')",
            params![src_ws.as_bytes(), src_proj.as_bytes(), format!("session:{sid}")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO profile_candidates \
             (workspace_id, project_id, source_kind, source_ref, topic_key, category, \
              statement, quote, observed_at, generality) \
             VALUES (?1, ?2, 'prompt', ?3, 'duptopic', 'workflow', 'stmt2', 'quote2', 2, 'general')",
            params![dst_ws.as_bytes(), dst_proj.as_bytes(), format!("session:{sid}")],
        )
        .unwrap();

        // Seed duplicate ingest key in both src and dst
        conn.execute(
            "INSERT INTO ingest_keys (project_id, key, seen_at, completed_at, session_id) \
             VALUES (?1, 'dupkey', 1, 1, ?2)",
            params![src_proj.as_bytes(), sid.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ingest_keys (project_id, key, seen_at, completed_at, session_id) \
             VALUES (?1, 'dupkey', 2, 2, NULL)",
            params![dst_proj.as_bytes()],
        )
        .unwrap();

        // Move must not fail with UNIQUE constraint error
        let summary = move_session(
            &mut conn,
            sid,
            dst_ws,
            dst_proj,
            PagesMode::Move,
            None,
            true,
        )
        .unwrap();
        assert!(summary.session_moved);

        // Exactly 1 candidate in dst for this session, 0 in src
        let count_dst: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM profile_candidates \
                 WHERE workspace_id = ?1 AND project_id = ?2 AND source_ref = ?3",
                params![
                    dst_ws.as_bytes(),
                    dst_proj.as_bytes(),
                    format!("session:{sid}")
                ],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count_dst, 1);
        let count_src: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM profile_candidates \
                 WHERE workspace_id = ?1 AND project_id = ?2 AND source_ref = ?3",
                params![
                    src_ws.as_bytes(),
                    src_proj.as_bytes(),
                    format!("session:{sid}")
                ],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count_src, 0);

        // Exactly 1 ingest key in dst with key 'dupkey', 0 in src
        let key_count_dst: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ingest_keys WHERE project_id = ?1 AND key = 'dupkey'",
                params![dst_proj.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(key_count_dst, 1);
        let key_count_src: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ingest_keys WHERE project_id = ?1 AND key = 'dupkey'",
                params![src_proj.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(key_count_src, 0);
    }

    #[test]
    fn ensure_project_workspace_rejects_stale_pair_before_disk_write() {
        let (_tmp, conn, ws, proj) = fresh_db();
        let other_ws = WorkspaceId::new();

        ensure_project_workspace(&conn, &ws, &proj).unwrap();
        assert!(
            matches!(
                ensure_project_workspace(&conn, &other_ws, &proj),
                Err(StoreError::NotFound(_))
            ),
            "a stale workspace/project pair must fail before wiki writes touch disk"
        );
    }

    #[test]
    fn ensure_project_workspace_separates_a_moved_project_from_a_missing_one() {
        let (_tmp, conn, ws, proj) = fresh_db();
        let other_ws = WorkspaceId::new();
        let ghost = ProjectId::new();

        // The project exists, but the caller carries a stale workspace: the
        // message has to name where it actually lives, or the reader cannot
        // tell a stale cache from a corrupt one.
        let moved = ensure_project_workspace(&conn, &other_ws, &proj).unwrap_err();
        let moved = moved.to_string();
        assert!(
            moved.contains(&ws.to_string()) && moved.contains(&other_ws.to_string()),
            "a moved project must name both the real and the supplied workspace, got: {moved}"
        );

        // No row at all. Saying this "does not belong to workspace X" sends
        // the reader hunting a scoping bug that is not there — the id is
        // simply dangling.
        let missing = ensure_project_workspace(&conn, &ws, &ghost)
            .unwrap_err()
            .to_string();
        assert!(
            missing.contains("does not exist"),
            "a dangling project id must be reported as missing, got: {missing}"
        );
        assert!(
            !missing.contains("does not belong to workspace"),
            "a dangling project id must not be described as a workspace mismatch, got: {missing}"
        );
    }

    #[test]
    fn ensure_workspace_with_id_rejects_id_name_mismatch() {
        let (_tmp, mut conn, _ws, _proj) = fresh_db();
        let id = WorkspaceId::new();

        ensure_workspace_with_id(&mut conn, id, "from-manifest").unwrap();
        let err = ensure_workspace_with_id(&mut conn, id, "other-name").unwrap_err();

        assert!(
            matches!(err, StoreError::Duplicate(_)),
            "same workspace id with different name must fail loudly; got {err:?}"
        );
    }

    #[test]
    fn ensure_project_with_id_rejects_existing_id_mismatch() {
        let (_tmp, mut conn, ws, _proj) = fresh_db();
        let id = ProjectId::new();

        ensure_project_with_id(&mut conn, id, ws, "from-manifest", Some("/repo/a"), None).unwrap();
        let err = ensure_project_with_id(&mut conn, id, ws, "renamed", Some("/repo/a"), None)
            .unwrap_err();

        assert!(
            matches!(err, StoreError::Duplicate(_)),
            "same project id with different manifest data must fail loudly; got {err:?}"
        );
    }

    /// V19 data-repair migration: observations whose `project_id`
    /// disagrees with their session's `project_id` are re-attributed
    /// to the session's project. Handoffs that carry a session id are
    /// repaired the same way. Project rows that become truly empty
    /// after repair are deleted. The migration is idempotent: re-run
    /// on a repaired DB updates / deletes nothing.
    #[test]
    fn v19_repairs_orphan_observation_attribution_and_purges_empty_projects() {
        use ai_memory_core::{NewObservation, ObservationKind, SessionId};

        // Apply migrations through V18 (not V19) so we can seed the
        // orphaned-attribution state V19 is designed to repair. If we
        // ran the full chain via `fresh_db`, V19 would already be in
        // the refinery history and re-invoking `migrations::run` below
        // would be a no-op.
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.sqlite");
        let mut conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::migrations::run_to(&mut conn, 18).unwrap();

        // Seed the bug shape with V18-and-earlier semantics: parent
        // project `manga-plus` and fragment project `reader` co-exist
        // in the same workspace; a session lives under `manga-plus`
        // and an observation was misattributed to `reader`.
        let ws = get_or_create_workspace(&mut conn, "default").unwrap();
        let parent = get_or_create_project(
            &mut conn,
            &ws,
            "manga-plus",
            Some("/mnt/data/Projects/manga-plus"),
        )
        .unwrap();
        let fragment = get_or_create_project(
            &mut conn,
            &ws,
            "reader",
            Some("/mnt/data/Projects/manga-plus/reader"),
        )
        .unwrap();

        let sid = SessionId::new();
        // Era-appropriate raw insert: this fixture stops at an older
        // schema on purpose (see `seed_historical_session`).
        seed_historical_session(
            &conn,
            &sid,
            &ws,
            &parent,
            ai_memory_core::AgentKind::ClaudeCode,
            Some("/mnt/data/Projects/manga-plus"),
        );

        // Three misattributed observations on the fragment.
        for i in 0..3 {
            insert_observation(
                &mut conn,
                &NewObservation {
                    occurred_at: None,
                    session_id: sid,
                    workspace_id: ws,
                    project_id: fragment,
                    kind: ObservationKind::PreToolUse,
                    extension: None,
                    source_event: None,
                    title: format!("call {i}"),
                    body: "body".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
            )
            .unwrap();
        }

        // Run the repair migration (V19). Target V19 explicitly rather than
        // the open-ended `run`: this test seeds rows first (leaving cached
        // statements on `sessions`), so letting a later table-rebuild
        // migration (V20+) run here would trip SQLITE_LOCKED on its
        // `DROP TABLE sessions`. Production runs migrations before any query,
        // so the rebuild is unaffected there.
        crate::migrations::run_to(&mut conn, 19).unwrap();

        // All observations now point at the parent.
        let cnt_parent: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM observations WHERE project_id = ?1",
                params![&parent.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cnt_parent, 3, "observations re-attributed to parent");

        // The fragment row is gone — it's truly empty post-repair.
        let frag_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM projects WHERE id = ?1",
                params![&fragment.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(frag_rows, 0, "fragment project row deleted");

        // Parent survives; it owns its rows.
        let parent_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM projects WHERE id = ?1",
                params![&parent.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(parent_rows, 1);
    }

    // Hollow-project sweep: deletes only rows with zero data of any kind
    // and past the age cutoff; reserved names survive even when hollow.
    #[test]
    fn sweep_hollow_projects_deletes_only_old_dataless_rows() {
        use ai_memory_core::{AgentKind, NewSession, SessionId};
        let (_tmp, mut conn, ws, _scratch) = fresh_db();

        // Hollow + old: delete. (Backdate created_at 8 days.)
        let hollow = get_or_create_project(&mut conn, &ws, "zt", None).unwrap();
        // Hollow + fresh: keep (inside the grace window).
        let fresh = get_or_create_project(&mut conn, &ws, "new-probe", None).unwrap();
        // Old but has a session: keep (not hollow).
        let with_data = get_or_create_project(&mut conn, &ws, "one-off", None).unwrap();
        // Old but has a managed workstream: keep (not hollow).
        let with_workstream = get_or_create_project(&mut conn, &ws, "managed-only", None).unwrap();
        // Reserved + hollow + old: keep.
        let global =
            get_or_create_project(&mut conn, &ws, ai_memory_core::GLOBAL_SCOPE_PROJECT, None)
                .unwrap();

        let eight_days_us: i64 = 8 * 24 * 60 * 60 * 1_000_000;
        for id in [&hollow, &with_data, &with_workstream, &global] {
            conn.execute(
                "UPDATE projects SET created_at = created_at - ?1 WHERE id = ?2",
                params![eight_days_us, &id.as_bytes()[..]],
            )
            .unwrap();
        }
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: SessionId::new(),
                workspace_id: ws,
                project_id: with_data,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        let managed = open_managed_run(&mut conn, &ws, &with_workstream);

        let deleted = sweep_hollow_projects(&mut conn, 7).unwrap();
        assert_eq!(deleted, vec!["zt".to_string()]);

        let exists = |id: &ai_memory_core::ProjectId| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM projects WHERE id = ?1",
                params![&id.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(exists(&hollow), 0, "old hollow row deleted");
        assert_eq!(exists(&fresh), 1, "fresh hollow row kept (grace window)");
        assert_eq!(exists(&with_data), 1, "data-bearing row kept");
        assert_eq!(
            exists(&with_workstream),
            1,
            "managed-workstream-bearing row kept"
        );
        assert_eq!(exists(&global), 1, "reserved _global kept even when hollow");
        let workstream_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM workstreams WHERE id = ?1",
                params![&managed.workstream_id.as_bytes()[..]],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(workstream_rows, 1, "managed workstream kept");
        let run_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM managed_runs WHERE id = ?1",
                params![&managed.run_id.as_bytes()[..]],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(run_rows, 1, "managed run kept");

        // Idempotent: a second pass deletes nothing.
        assert!(sweep_hollow_projects(&mut conn, 7).unwrap().is_empty());
    }

    #[test]
    fn sweep_hollow_projects_preserves_projects_with_only_retrieval_history() {
        let (_tmp, mut conn, workspace_id, _scratch) = fresh_db();
        let with_history =
            get_or_create_project(&mut conn, &workspace_id, "query-only", None).unwrap();
        let empty = get_or_create_project(&mut conn, &workspace_id, "empty-probe", None).unwrap();
        let eight_days_us: i64 = 8 * 24 * 60 * 60 * 1_000_000;
        conn.execute(
            "UPDATE projects SET created_at = created_at - ?1 WHERE id IN (?2, ?3)",
            params![eight_days_us, with_history.as_bytes(), empty.as_bytes()],
        )
        .unwrap();

        crate::retrieval_history::record_retrieval_history(
            &mut conn,
            &crate::NewRetrievalHistory {
                workspace_id,
                project_id: with_history,
                session_id: ai_memory_core::SessionId::new(),
                query: "no hits yet".into(),
                scope_kind: "project".into(),
                source: "fts".into(),
                result_limit: None,
                min_relevance: None,
                filters: None,
                duration_us: 0,
                result_count: 0,
                notice: None,
                hits: Vec::new(),
            },
            crate::DEFAULT_RETRIEVAL_HISTORY_RETENTION,
        )
        .unwrap();

        let deleted = sweep_hollow_projects(&mut conn, 7).unwrap();
        assert_eq!(deleted, vec!["empty-probe"]);
        let recorded: String = conn
            .query_row(
                "SELECT query FROM retrieval_history WHERE project_id = ?1",
                [with_history.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(recorded, "no hits yet");
    }

    #[test]
    fn sweep_hollow_projects_preserves_purged_session_tombstones() {
        use ai_memory_core::{AgentKind, NewSession, SessionId};

        let (_tmp, mut conn, workspace_id, _scratch) = fresh_db();
        let project_id = get_or_create_project(&mut conn, &workspace_id, "purged", None).unwrap();
        conn.execute(
            "UPDATE projects SET created_at = created_at - ?1 WHERE id = ?2",
            params![8 * 24 * 60 * 60 * 1_000_000_i64, project_id.as_bytes()],
        )
        .unwrap();
        let session_id = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id,
                project_id,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();
        purge_session(
            &mut conn,
            workspace_id,
            project_id,
            session_id,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();

        assert!(sweep_hollow_projects(&mut conn, 7).unwrap().is_empty());
        let retained: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM purged_sessions WHERE session_id = ?1 AND project_id = ?2",
                params![session_id.as_bytes(), project_id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(retained, 1, "purge replay protection must outlive cleanup");
    }

    #[test]
    fn sweep_hollow_projects_preserves_message_senders_recipients_and_history() {
        let mut failures = Vec::new();
        for state in ["pending", "claimed", "cancelled"] {
            for old_sender in [true, false] {
                let (_tmp, mut conn, from_ws, _) = fresh_db();
                let to_ws = get_or_create_workspace(&mut conn, "recipient-workspace").unwrap();
                let from = get_or_create_project(&mut conn, &from_ws, "sender", None).unwrap();
                let to = get_or_create_project(&mut conn, &to_ws, "recipient", None).unwrap();
                let empty = get_or_create_project(&mut conn, &from_ws, "empty", None).unwrap();
                let old = if old_sender { from } else { to };
                conn.execute(
                    "UPDATE projects SET created_at = created_at - ?1 WHERE id IN (?2, ?3)",
                    params![
                        8 * 24 * 60 * 60 * 1_000_000_i64,
                        old.as_bytes(),
                        empty.as_bytes()
                    ],
                )
                .unwrap();

                // The message is fresh even though one project is old. No
                // lifecycle session or page otherwise protects either end.
                let id = insert_message(
                    &mut conn,
                    &NewAgentMessage {
                        from_workspace_id: from_ws,
                        from_project_id: from,
                        from_agent: AgentKind::Codex,
                        from_session_id: None,
                        from_owner_user: None,
                        to_workspace_id: to_ws,
                        to_project_id: to,
                        subject: Some("Retained message".into()),
                        body: "Keep the request and its history".into(),
                        nature: ai_memory_core::MessageNature::Unknown,
                        evidence: None,
                        to_agent: None,
                    },
                )
                .unwrap();
                match state {
                    "claimed" => {
                        let claimed = pop_message(
                            &mut conn,
                            &MessageClaim {
                                workspace_id: to_ws,
                                project_id: to,
                                claiming_agent: AgentKind::Codex,
                                claiming_session: None,
                                claiming_user: None,
                            },
                            Some(id),
                        )
                        .unwrap();
                        assert!(claimed.is_some());
                    }
                    "cancelled" => {
                        assert_eq!(
                            cancel_messages(&mut conn, &from_ws, &from, Some(id)).unwrap(),
                            1
                        );
                    }
                    _ => {}
                }

                let deleted = sweep_hollow_projects(&mut conn, 7).unwrap();
                let empty_count: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM projects WHERE id = ?1",
                        [empty.as_bytes()],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    empty_count, 0,
                    "genuinely hollow projects must still be removed"
                );
                let endpoints: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM projects WHERE id IN (?1, ?2)",
                        params![from.as_bytes(), to.as_bytes()],
                        |r| r.get(0),
                    )
                    .unwrap();
                let retained: Option<(String, String)> = conn
                    .query_row(
                        "SELECT state, body FROM agent_messages WHERE id = ?1",
                        [id.as_bytes()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .unwrap();
                if deleted != ["empty"]
                    || endpoints != 2
                    || retained != Some((state.into(), "Keep the request and its history".into()))
                {
                    failures.push(format!("{state}, old_sender={old_sender}: deleted={deleted:?}, endpoints={endpoints}, message={retained:?}"));
                }
                assert!(sweep_hollow_projects(&mut conn, 7).unwrap().is_empty());
            }
        }
        assert!(
            failures.is_empty(),
            "message-bearing projects were swept: {failures:#?}"
        );
    }

    /// Insert a `sessions` row using only the columns that have existed since
    /// V01, for fixtures that deliberately stop at an older schema version.
    /// The production `begin_session` writes whatever columns the CURRENT
    /// schema has — including V40's `actor_user`, which these fixtures'
    /// `sessions` tables do not have yet.
    fn seed_historical_session(
        conn: &Connection,
        id: &ai_memory_core::SessionId,
        workspace_id: &WorkspaceId,
        project_id: &ProjectId,
        agent_kind: ai_memory_core::AgentKind,
        cwd: Option<&str>,
    ) {
        conn.execute(
            "INSERT INTO sessions \
             (id, workspace_id, project_id, agent_kind, cwd, started_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id.as_bytes(),
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                agent_kind.as_str(),
                cwd,
                Timestamp::now().as_microsecond(),
            ],
        )
        .unwrap();
    }

    /// V27 re-runs the V19 repair for the fragments that accumulated
    /// after V19: non-git parents have no repo_path, so the v0.12.2
    /// prefix guard couldn't anchor subdirectory cwds and per-event
    /// basename derivation kept minting fragment projects. Idempotent:
    /// a second pass repairs nothing.
    #[test]
    fn v27_reattributes_nongit_fragments_and_preserves_reserved_projects() {
        use ai_memory_core::{NewObservation, ObservationKind, SessionId};

        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.sqlite");
        let mut conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::migrations::run_to(&mut conn, 26).unwrap();

        // Non-git parent (repo_path NULL — the production shape) plus a
        // basename fragment holding misattributed observations, and the
        // reserved projects that must survive even when empty.
        let ws = get_or_create_workspace(&mut conn, "default").unwrap();
        let parent = get_or_create_project(&mut conn, &ws, "tiktok_analysis", None).unwrap();
        let fragment = get_or_create_project(&mut conn, &ws, "sources", None).unwrap();
        let scratch = get_or_create_project(&mut conn, &ws, "scratch", None).unwrap();
        let global = get_or_create_project(&mut conn, &ws, "_global", None).unwrap();

        let sid = SessionId::new();
        // Seeded with era-appropriate SQL rather than `begin_session`: this
        // fixture stops at an older schema on purpose, and the production
        // helper writes whatever columns the CURRENT schema has.
        seed_historical_session(
            &conn,
            &sid,
            &ws,
            &parent,
            ai_memory_core::AgentKind::ClaudeCode,
            Some("/home/user/tiktok_analysis"),
        );
        for i in 0..4 {
            insert_observation(
                &mut conn,
                &NewObservation {
                    occurred_at: None,
                    session_id: sid,
                    workspace_id: ws,
                    project_id: fragment,
                    kind: ObservationKind::PostToolUse,
                    extension: None,
                    source_event: None,
                    title: format!("call {i}"),
                    body: "body".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
            )
            .unwrap();
        }

        crate::migrations::run_to(&mut conn, 27).unwrap();

        let count = |sql: &str, id: &ai_memory_core::ProjectId| -> i64 {
            conn.query_row(sql, params![&id.as_bytes()[..]], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM observations WHERE project_id = ?1",
                &parent
            ),
            4,
            "observations re-attributed to the non-git parent"
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM projects WHERE id = ?1", &fragment),
            0,
            "emptied fragment row deleted"
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM projects WHERE id = ?1", &scratch),
            1,
            "scratch is reserved and survives empty"
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM projects WHERE id = ?1", &global),
            1,
            "_global is reserved and survives empty"
        );

        // Idempotency: replay V27's statements directly (refinery won't
        // re-run an applied version); zero rows change.
        let sql = include_str!("../migrations/V27__repair_nongit_fragment_attribution.sql");
        conn.execute_batch(sql).unwrap();
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM observations WHERE project_id = ?1",
                &parent
            ),
            4
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM projects WHERE id = ?1", &scratch),
            1
        );
    }

    #[test]
    fn v20_adds_grok_and_preserves_sessions_invariants_on_upgraded_db() {
        use ai_memory_core::{NewObservation, ObservationKind, SessionId};

        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.sqlite");
        let ws;
        let proj;
        let existing_sid = SessionId::new();

        {
            let mut conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
            crate::migrations::run_to(&mut conn, 19).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            ws = get_or_create_workspace(&mut conn, "default").unwrap();
            proj = get_or_create_project(&mut conn, &ws, "scratch", None).unwrap();
            // Era-appropriate raw insert: this fixture stops at an older
            // schema on purpose (see `seed_historical_session`).
            seed_historical_session(
                &conn,
                &existing_sid,
                &ws,
                &proj,
                ai_memory_core::AgentKind::ClaudeCode,
                None,
            );
            insert_observation(
                &mut conn,
                &NewObservation {
                    occurred_at: None,
                    session_id: existing_sid,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "before v20".into(),
                    body: "existing observation survives table rebuild".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
            )
            .unwrap();
        }

        let mut conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        crate::migrations::run_to(&mut conn, 20).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();

        // Era-appropriate raw insert (see `seed_historical_session`):
        // this fixture asserts the migration's widened CHECK accepts the
        // newly added agent kind on an upgraded database.
        seed_historical_session(
            &conn,
            &SessionId::new(),
            &ws,
            &proj,
            ai_memory_core::AgentKind::Grok,
            None,
        );

        let obs_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM observations WHERE session_id = ?1",
                params![existing_sid.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(obs_count, 1, "V20 must preserve existing observations");

        let index_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master \
                 WHERE type = 'index' \
                   AND name IN ('idx_sessions_recent', 'idx_sessions_project', 'idx_sessions_started_at')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index_count, 3, "V20 must recreate sessions indexes");

        let trigger_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master \
                 WHERE type = 'trigger' AND name = 'sessions_ws_proj_pairing_ai'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            trigger_count, 1,
            "V20 must recreate the V18 pairing trigger"
        );

        let other_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let other_proj =
            get_or_create_project(&mut conn, &other_ws, "other-project", None).unwrap();
        // Raw insert on purpose: the fixture sits on an older schema, and
        // what is under test is the pairing TRIGGER rejecting a session
        // whose workspace does not own its project.
        let err = conn
            .execute(
                "INSERT INTO sessions \
                 (id, workspace_id, project_id, agent_kind, cwd, started_at) \
                 VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
                params![
                    SessionId::new().as_bytes(),
                    ws.as_bytes(),
                    other_proj.as_bytes(),
                    ai_memory_core::AgentKind::Grok.as_str(),
                    Timestamp::now().as_microsecond(),
                ],
            )
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("sessions.workspace_id does not match"),
            "pairing trigger must reject split-brain sessions after V20: {err}"
        );

        let fk_violations: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(fk_violations, 0, "V20 must leave foreign keys clean");
    }

    #[test]
    fn v25_adds_pi_and_preserves_sessions_invariants_on_upgraded_db() {
        use ai_memory_core::SessionId;

        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.sqlite");
        let ws;
        let proj;
        let existing_sid = SessionId::new();

        {
            let mut conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
            crate::migrations::run_to(&mut conn, 24).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            ws = get_or_create_workspace(&mut conn, "default").unwrap();
            proj = get_or_create_project(&mut conn, &ws, "scratch", None).unwrap();
            // Era-appropriate raw insert: this fixture stops at an older
            // schema on purpose (see `seed_historical_session`).
            seed_historical_session(
                &conn,
                &existing_sid,
                &ws,
                &proj,
                ai_memory_core::AgentKind::ClaudeCode,
                None,
            );
        }

        let mut conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        crate::migrations::run_to(&mut conn, 25).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();

        // Era-appropriate raw insert (see `seed_historical_session`):
        // this fixture asserts the migration's widened CHECK accepts the
        // newly added agent kind on an upgraded database.
        seed_historical_session(
            &conn,
            &SessionId::new(),
            &ws,
            &proj,
            ai_memory_core::AgentKind::Pi,
            None,
        );

        let session_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(session_count, 2, "V25 must preserve existing sessions");

        let index_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master \
                 WHERE type = 'index' \
                   AND name IN ('idx_sessions_recent', 'idx_sessions_project', 'idx_sessions_started_at', 'idx_sessions_scope_ended')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index_count, 4, "V25 must recreate sessions indexes");

        let trigger_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master \
                 WHERE type = 'trigger' AND name = 'sessions_ws_proj_pairing_ai'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            trigger_count, 1,
            "V25 must recreate the V18 pairing trigger"
        );

        let scheduler_trigger_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master \
                 WHERE type = 'trigger' AND name = 'auto_improve_scheduler_claims_session_pairing_ai'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            scheduler_trigger_count, 1,
            "V25 must recreate the V22 scheduler/session pairing trigger"
        );

        let fk_violations: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(fk_violations, 0, "V25 must leave foreign keys clean");
    }

    #[test]
    fn v28_adds_devin_and_preserves_sessions_invariants_on_upgraded_db() {
        use ai_memory_core::SessionId;

        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.sqlite");
        let ws;
        let proj;
        let existing_sid = SessionId::new();

        {
            let mut conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
            crate::migrations::run_to(&mut conn, 25).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            ws = get_or_create_workspace(&mut conn, "default").unwrap();
            proj = get_or_create_project(&mut conn, &ws, "scratch", None).unwrap();
            // Era-appropriate raw insert: this fixture stops at an older
            // schema on purpose (see `seed_historical_session`).
            seed_historical_session(
                &conn,
                &existing_sid,
                &ws,
                &proj,
                ai_memory_core::AgentKind::ClaudeCode,
                None,
            );
        }

        // Run through V26 (Zero) and V27 (unrelated data repair) too, not
        // just straight to V28: this proves the whole upgrade chain composes
        // on a pre-V26 database, not just V28 applied in isolation.
        let mut conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        crate::migrations::run_to(&mut conn, 28).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();

        // Era-appropriate raw insert (see `seed_historical_session`):
        // this fixture asserts the migration's widened CHECK accepts the
        // newly added agent kind on an upgraded database.
        seed_historical_session(
            &conn,
            &SessionId::new(),
            &ws,
            &proj,
            ai_memory_core::AgentKind::Devin,
            None,
        );

        let session_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(session_count, 2, "V28 must preserve existing sessions");

        let index_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master \
                 WHERE type = 'index' \
                   AND name IN ('idx_sessions_recent', 'idx_sessions_project', 'idx_sessions_started_at', 'idx_sessions_scope_ended')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index_count, 4, "V28 must recreate sessions indexes");

        let trigger_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master \
                 WHERE type = 'trigger' AND name = 'sessions_ws_proj_pairing_ai'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            trigger_count, 1,
            "V28 must recreate the V18 pairing trigger"
        );

        let scheduler_trigger_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master \
                 WHERE type = 'trigger' AND name = 'auto_improve_scheduler_claims_session_pairing_ai'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            scheduler_trigger_count, 1,
            "V28 must recreate the V22 scheduler/session pairing trigger"
        );

        let fk_violations: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(fk_violations, 0, "V28 must leave foreign keys clean");

        let other_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let other_proj =
            get_or_create_project(&mut conn, &other_ws, "other-project", None).unwrap();
        // Raw insert on purpose: the fixture sits on an older schema, and
        // what is under test is the pairing TRIGGER rejecting a session
        // whose workspace does not own its project.
        let err = conn
            .execute(
                "INSERT INTO sessions \
                 (id, workspace_id, project_id, agent_kind, cwd, started_at) \
                 VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
                params![
                    SessionId::new().as_bytes(),
                    ws.as_bytes(),
                    other_proj.as_bytes(),
                    ai_memory_core::AgentKind::Devin.as_str(),
                    Timestamp::now().as_microsecond(),
                ],
            )
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("sessions.workspace_id does not match"),
            "pairing trigger must reject split-brain sessions after V28: {err}"
        );

        let fk_violations: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(
            fk_violations, 0,
            "V28 must leave foreign keys clean after pairing test"
        );
    }

    /// V19 is idempotent: re-running on a repaired DB is a no-op.
    /// Also asserts the initial run on a clean DB (no orphans, no
    /// empty fragments) is a no-op.
    #[test]
    fn v19_is_idempotent() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        // fresh_db already ran the full chain (including V19). Seed a
        // few valid rows to ensure they survive a re-run.
        upsert_page(&mut conn, &page(ws, proj, "notes/a.md", "body")).unwrap();
        let before: (i64, i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM projects), \
                        (SELECT COUNT(*) FROM observations), \
                        (SELECT COUNT(*) FROM pages)",
                params![],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        crate::migrations::run(&mut conn).unwrap();
        let after: (i64, i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM projects), \
                        (SELECT COUNT(*) FROM observations), \
                        (SELECT COUNT(*) FROM pages)",
                params![],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            before, after,
            "V19 must be a no-op on already-repaired data"
        );
    }

    /// `scratch` keeps its standalone handoffs even when it would
    /// otherwise look empty. CLAUDE.md invariant #15a names it as the
    /// defensive default for hook events that arrive without a usable
    /// cwd; the V19 DELETE explicitly carves it out.
    #[test]
    fn v19_preserves_scratch_with_standalone_handoffs() {
        use ai_memory_core::{AgentKind, NewHandoff};

        let (_tmp, mut conn, ws, _proj) = fresh_db();
        // Add a standalone handoff to scratch (no from_session_id).
        let scratch = get_or_create_project(&mut conn, &ws, "scratch", None).unwrap();
        insert_handoff(
            &mut conn,
            &NewHandoff {
                workspace_id: ws,
                project_id: scratch,
                from_session_id: None,
                from_agent: AgentKind::ClaudeCode,
                to_agent: None,
                cwd: None,
                summary: "standalone".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();

        crate::migrations::run(&mut conn).unwrap();

        let scratch_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM projects WHERE name = 'scratch'",
                params![],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            scratch_rows, 1,
            "scratch must survive even if it looks empty"
        );
        let scratch_handoffs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM handoffs WHERE project_id = ?1",
                params![&scratch.as_bytes()[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(scratch_handoffs, 1);
    }

    /// Seed a minimal `pages` row against a pre-V36 schema. Migration-era
    /// tests run old schemas, where current `upsert_page` — which writes
    /// the V36 `expires_at` column — cannot be used to seed fixtures.
    pub(crate) fn insert_page_pre_v36(conn: &Connection, page: &NewPage) -> PageId {
        let id = PageId::new();
        let now = Timestamp::now().as_microsecond();
        let body_sha256: [u8; 32] = {
            let mut hasher = Sha256::new();
            hasher.update(page.body.as_bytes());
            hasher.finalize().into()
        };
        conn.execute(
            "INSERT INTO pages \
             (id, workspace_id, project_id, path, path_search, title, tier, body, \
              body_sha256, frontmatter_json, is_latest, pinned, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11, ?12, ?12)",
            params![
                id.as_bytes(),
                page.workspace_id.as_bytes(),
                page.project_id.as_bytes(),
                page.path.as_str(),
                path_search_text(page.path.as_str()),
                page.title,
                page.tier.as_str(),
                page.body,
                body_sha256.as_slice(),
                serde_json::to_string(&page.frontmatter_json).unwrap(),
                i64::from(page.pinned),
                now,
            ],
        )
        .unwrap();
        id
    }

    #[test]
    fn v18_migration_refuses_existing_split_brain_rows() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.sqlite");
        let mut conn = Connection::open(&db_path).unwrap();
        crate::migrations::run_to(&mut conn, 17).unwrap();

        let src_ws = get_or_create_workspace(&mut conn, "src").unwrap();
        let stale_ws = get_or_create_workspace(&mut conn, "stale").unwrap();
        let proj = get_or_create_project(&mut conn, &src_ws, "scratch", None).unwrap();
        let mut bad_page = page(src_ws, proj, "notes/split.md", "body");
        bad_page.workspace_id = stale_ws;
        insert_page_pre_v36(&conn, &bad_page);

        let err = crate::migrations::run_to(&mut conn, 18).unwrap_err();
        assert!(
            err.to_string().contains("CHECK constraint failed"),
            "V18 must abort instead of preserving split-brain rows: {err}"
        );
    }

    /// V18 integrity triggers: an INSERT whose `workspace_id` disagrees with
    /// the project's actual workspace ABORTs (the split-brain a stale hook
    /// cache would otherwise create), while the consistent pair inserts fine.
    #[test]
    fn insert_with_mismatched_workspace_is_rejected() {
        use ai_memory_core::ObservationKind;

        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other_ws = get_or_create_workspace(&mut conn, "other").unwrap();

        // A page under the WRONG workspace (project lives in `ws`) is refused.
        let mut bad_page = page(ws, proj, "notes/a.md", "body");
        bad_page.workspace_id = other_ws;
        assert!(
            upsert_page(&mut conn, &bad_page).is_err(),
            "page insert with mismatched workspace must abort"
        );

        // The consistent pair inserts fine.
        upsert_page(&mut conn, &page(ws, proj, "notes/a.md", "body")).unwrap();

        // The session insert is guarded too: a mismatched pair aborts.
        let bad_sid = SessionId::new();
        assert!(
            begin_session(
                &mut conn,
                &NewSession {
                    occurred_at: None,
                    id: bad_sid,
                    workspace_id: other_ws,
                    project_id: proj,
                    agent_kind: AgentKind::ClaudeCode,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                },
            )
            .is_err(),
            "session insert with mismatched workspace must abort"
        );

        let sid = SessionId::new();
        begin_session(
            &mut conn,
            &NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
            },
        )
        .unwrap();

        // The split-brain case the maintainer flagged: a hook writes an
        // observation with a stale workspace id for a moved project.
        let mismatched_obs = NewObservation {
            occurred_at: None,
            session_id: sid,
            workspace_id: other_ws,
            project_id: proj,
            kind: ObservationKind::UserPrompt,
            extension: None,
            source_event: None,
            title: "t".into(),
            body: "b".into(),
            importance: 5,
            file_path: None,
            trust_class: None,
        };
        assert!(
            insert_observation(&mut conn, &mismatched_obs).is_err(),
            "observation insert with mismatched workspace must abort"
        );

        // Same observation under the correct workspace is accepted.
        let good_obs = NewObservation {
            workspace_id: ws,
            ..mismatched_obs
        };
        insert_observation(&mut conn, &good_obs).unwrap();

        // The handoff insert is the fourth INSERT trigger; audit flagged
        // that the original V18 test omitted it, so the only coverage
        // for the handoffs trigger was the temp-table CHECK on migration.
        // Assert the BEFORE INSERT trigger fires on a stale pair, and
        // a corrected pair lands cleanly.
        let mismatched_handoff = NewHandoff {
            workspace_id: other_ws,
            project_id: proj,
            from_session_id: None,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: None,
            summary: "stale".into(),
            open_questions: vec![],
            next_steps: vec![],
            files_touched: vec![],
            owner_user: None,
        };
        assert!(
            insert_handoff(&mut conn, &mismatched_handoff).is_err(),
            "handoff insert with mismatched workspace must abort"
        );
        let good_handoff = NewHandoff {
            workspace_id: ws,
            ..mismatched_handoff
        };
        insert_handoff(&mut conn, &good_handoff).unwrap();
    }

    /// Regression for the rename-vs-purge race that live exploration
    /// caught: a `rename_project` for a row that was deleted between
    /// the admin handler's `lookup_ws_proj_no_create` and the
    /// `UPDATE projects` used to silently return `Ok(())` — the admin
    /// endpoint then responded `200 OK` for an operation that touched
    /// zero rows, contradicting the concurrent purge's (also `200 OK`)
    /// destruction of the same project. After the fix, the writer
    /// returns `StoreError::NotFound`, which the admin handler maps to
    /// `404 Not Found`. Pins both the writer-side semantic and a
    /// concrete recipe for the failure shape so a future refactor
    /// can't quietly downgrade the error back to a silent Ok.
    /// A folder-named project holding the sessions (`api`) and the empty
    /// remote-named project that owns the repository identity (`acme-api`):
    /// the state #1993 left behind.
    fn split_projects(conn: &mut Connection, ws: &WorkspaceId) -> (ProjectId, ProjectId) {
        let folder = get_or_create_project(conn, ws, "api", None).unwrap();
        begin_session(conn, &hook_session(SessionId::new(), *ws, folder, None)).unwrap();
        let (remote, _) = resolve_project_by_identity(
            conn,
            ws,
            &acme_api_identity(),
            ai_memory_core::repository_identity::IdentityStyle::Path,
            false,
            "acme-api",
            None,
            None,
            None,
            crate::AccessMode::Open,
        )
        .unwrap();
        assert_ne!(folder, remote, "the fixture must reproduce the split");
        (folder, remote)
    }

    fn acme_api_identity() -> ai_memory_core::repository_identity::RepositoryIdentity {
        ai_memory_core::repository_identity::RepositoryIdentity {
            identity: "github.com/acme/api".into(),
            source: ai_memory_core::repository_identity::IdentitySource::GitRemote,
        }
    }

    fn name_and_identity(conn: &Connection, id: &ProjectId) -> (String, String) {
        conn.query_row(
            "SELECT name, identity FROM projects WHERE id = ?1",
            [id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    }

    /// Identity-based resolution reaches the session-holding project after the
    /// move, for a fresh split and for one already renamed by hand (the
    /// half-repaired state 3.4.1's two renames left), and a second call
    /// changes nothing.
    #[test]
    fn adopt_project_identity_routes_the_remote_to_the_session_project() {
        for renamed_by_hand in [false, true] {
            let (_tmp, mut conn, ws, _) = fresh_db();
            let (folder, remote) = split_projects(&mut conn, &ws);
            if renamed_by_hand {
                rename_project(&mut conn, &ws, &remote, "acme-api-split-20261105", None).unwrap();
                rename_project(&mut conn, &ws, &folder, "acme-api", None).unwrap();
            }
            let adopted = adopt_project_identity(
                &mut conn,
                &ws,
                &folder,
                &remote,
                Some("acme-api-split-20261105"),
                None,
            )
            .unwrap();
            assert_eq!(
                adopted,
                AdoptedProjectIdentity {
                    project: "acme-api".into(),
                    previous: String::from(if renamed_by_hand { "acme-api" } else { "api" }),
                    archived: "acme-api-split-20261105".into(),
                    identity: "github.com/acme/api".into(),
                },
                "renamed_by_hand={renamed_by_hand}"
            );
            assert_eq!(
                name_and_identity(&conn, &folder),
                ("acme-api".into(), "github.com/acme/api".into())
            );
            assert_eq!(
                name_and_identity(&conn, &remote),
                ("acme-api-split-20261105".into(), String::new())
            );
            let (resolved, _) = resolve_project_by_identity(
                &mut conn,
                &ws,
                &acme_api_identity(),
                ai_memory_core::repository_identity::IdentityStyle::Path,
                false,
                "acme-api",
                None,
                None,
                None,
                crate::AccessMode::Open,
            )
            .unwrap();
            assert_eq!(resolved, folder, "renamed_by_hand={renamed_by_hand}");
            let again =
                adopt_project_identity(&mut conn, &ws, &folder, &remote, None, None).unwrap();
            assert_eq!(
                again,
                AdoptedProjectIdentity {
                    previous: "acme-api".into(),
                    ..adopted
                },
                "applying it twice changes nothing"
            );
        }
    }

    /// Each refusal leaves both projects exactly as they were.
    #[test]
    fn adopt_project_identity_refuses_anything_that_could_hide_data() {
        let (_tmp, mut conn, ws, _) = fresh_db();
        let (folder, remote) = split_projects(&mut conn, &ws);
        let before = (
            name_and_identity(&conn, &folder),
            name_and_identity(&conn, &remote),
        );
        let refused = |conn: &mut Connection, into: &ProjectId, from: &ProjectId| {
            let error = adopt_project_identity(conn, &ws, into, from, None, None).unwrap_err();
            assert!(matches!(error, StoreError::InvalidState(_)), "{error:?}");
        };
        // The session project cannot give away the identity it lacks, and a
        // project cannot adopt itself.
        refused(&mut conn, &remote, &folder);
        refused(&mut conn, &folder, &folder);
        // The remote project holds a session of its own.
        let session = SessionId::new();
        begin_session(&mut conn, &hook_session(session, ws, remote, None)).unwrap();
        refused(&mut conn, &folder, &remote);
        assert_eq!(
            (
                name_and_identity(&conn, &folder),
                name_and_identity(&conn, &remote)
            ),
            before
        );
        // The session project already belongs to another repository.
        let (_tmp, mut conn, ws, _) = fresh_db();
        let (folder, remote) = split_projects(&mut conn, &ws);
        conn.execute(
            "UPDATE projects SET identity = 'github.com/acme/other', identity_source = 'git_remote' \
             WHERE id = ?1",
            [folder.as_bytes()],
        )
        .unwrap();
        let error =
            adopt_project_identity(&mut conn, &ws, &folder, &remote, None, None).unwrap_err();
        assert!(matches!(error, StoreError::InvalidState(_)), "{error:?}");
        assert_eq!(name_and_identity(&conn, &remote).1, "github.com/acme/api");
    }

    /// The split renaming cannot repair: both halves hold sessions, so the
    /// operator merges the remote-named project into the folder-named one,
    /// the direction `ai-memory run` prints. The repository identity sits on
    /// the row the merge deletes. It has to end up on the survivor, or the
    /// next capture from that checkout opens a third project.
    #[test]
    fn merge_project_hands_the_repository_identity_to_the_surviving_project() {
        let coordinates = |conn: &Connection, id: &ProjectId| -> [String; 4] {
            conn.query_row(
                "SELECT identity, identity_source, canonical_name, legacy_name \
                 FROM projects WHERE id = ?1",
                [id.as_bytes()],
                |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?]),
            )
            .unwrap()
        };

        let (_tmp, mut conn, ws, _) = fresh_db();
        let (folder, remote) = split_projects(&mut conn, &ws);
        let session = SessionId::new();
        begin_session(&mut conn, &hook_session(session, ws, remote, None)).unwrap();
        end_session(&mut conn, &session, None).unwrap();
        let carried = coordinates(&conn, &remote);
        assert_eq!(carried[0], "github.com/acme/api");
        assert!(coordinates(&conn, &folder).iter().all(String::is_empty));

        // A dry run leaves the identity where it was.
        merge_project(&mut conn, ws, remote, folder, &[], false).unwrap();
        assert_eq!(coordinates(&conn, &remote), carried);
        assert!(coordinates(&conn, &folder).iter().all(String::is_empty));

        merge_project(&mut conn, ws, remote, folder, &[], true).unwrap();
        assert_eq!(coordinates(&conn, &folder), carried);
        assert_eq!(name_and_identity(&conn, &folder).0, "api");
        let (resolved, _) = resolve_project_by_identity(
            &mut conn,
            &ws,
            &acme_api_identity(),
            ai_memory_core::repository_identity::IdentityStyle::Path,
            false,
            "acme-api",
            None,
            None,
            None,
            crate::AccessMode::Open,
        )
        .unwrap();
        assert_eq!(
            resolved, folder,
            "identity-based resolution must reach the merged project"
        );

        // A target that already belongs to another repository keeps its own
        // identity: one project routes one repository.
        let (_tmp, mut conn, ws, _) = fresh_db();
        let (folder, remote) = split_projects(&mut conn, &ws);
        conn.execute(
            "UPDATE projects SET identity = 'github.com/acme/other', \
             identity_source = 'git_remote' WHERE id = ?1",
            [folder.as_bytes()],
        )
        .unwrap();
        merge_project(&mut conn, ws, remote, folder, &[], true).unwrap();
        let (_, kept) = name_and_identity(&conn, &folder);
        assert_eq!(kept, "github.com/acme/other");
    }

    #[test]
    fn rename_project_after_purge_returns_not_found() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        // Simulate the post-purge state: project row gone.
        // `purge_project` drives the cascading deletes we want here.
        let _ = purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            false,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect("purge of fresh project should succeed");
        // Now try to rename the project that no longer exists. The
        // pre-fix code returned `Ok(())` because `UPDATE` affected
        // zero rows. The fix returns `NotFound` so admin handlers
        // can respond 404 honestly.
        let err = rename_project(&mut conn, &ws, &proj, "renamed", None)
            .expect_err("rename of purged project must error");
        match err {
            StoreError::NotFound(_) => {}
            other => panic!("expected StoreError::NotFound, got {other:?}"),
        }
    }

    /// Belt-and-suspenders for the common path: rename of an existing
    /// project still succeeds. Without this, a future "always return
    /// NotFound" regression would also pass the test above by accident.
    #[test]
    fn rename_project_of_live_project_succeeds() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        rename_project(&mut conn, &ws, &proj, "renamed-live", None)
            .expect("rename of live project must succeed");
    }

    #[test]
    fn rename_project_reresolves_links_to_old_and_new_names() {
        let (_tmp, mut conn, default, target) = fresh_db();
        let other = get_or_create_workspace(&mut conn, "other").unwrap();
        let sibling = get_or_create_project(&mut conn, &other, "scratch", None).unwrap();
        let target_path = "notes/target.md";
        let target_page =
            upsert_page(&mut conn, &page(default, target, target_path, "target")).unwrap();
        let sibling_page =
            upsert_page(&mut conn, &page(other, sibling, target_path, "sibling")).unwrap();

        let link = |workspace: Option<&str>, project: Option<&str>| LinkTarget {
            workspace: workspace.map(str::to_owned),
            project: project.map(str::to_owned),
            path: PagePath::new(target_path).unwrap(),
            relation: None,
        };
        let mut local = page(default, target, "notes/local.md", "local");
        local.links = vec![
            link(None, None),
            link(None, Some("scratch")),
            link(None, Some("renamed")),
        ];
        let local_id = upsert_page(&mut conn, &local).unwrap();
        let mut remote = page(other, sibling, "notes/remote.md", "remote");
        remote.links = vec![
            link(None, Some("scratch")),
            link(Some("default"), Some("scratch")),
            link(Some("default"), Some("renamed")),
        ];
        let remote_id = upsert_page(&mut conn, &remote).unwrap();
        let resolved = |conn: &Connection, source: PageId, ws, proj| {
            let blob: Option<Vec<u8>> = conn
                .query_row(
                    "SELECT to_page_id FROM links \
                     WHERE from_page_id = ?1 AND to_workspace IS ?2 AND to_project IS ?3",
                    params![source.as_bytes(), ws, proj],
                    |row| row.get(0),
                )
                .unwrap();
            blob.map(|id| PageId::from_slice(&id).unwrap())
        };
        let cases = [
            (local_id, None, None, Some(target_page), Some(target_page)),
            (local_id, None, Some("scratch"), Some(target_page), None),
            (local_id, None, Some("renamed"), None, Some(target_page)),
            (
                remote_id,
                None,
                Some("scratch"),
                Some(sibling_page),
                Some(sibling_page),
            ),
            (
                remote_id,
                Some("default"),
                Some("scratch"),
                Some(target_page),
                None,
            ),
            (
                remote_id,
                Some("default"),
                Some("renamed"),
                None,
                Some(target_page),
            ),
        ];
        for (source, ws, proj, before, _) in cases {
            assert_eq!(resolved(&conn, source, ws, proj), before);
        }
        rename_project(&mut conn, &default, &target, "renamed", None).unwrap();
        for (source, ws, proj, _, after) in cases {
            assert_eq!(resolved(&conn, source, ws, proj), after, "{ws:?}/{proj:?}");
        }
    }

    #[test]
    fn rename_project_reresolves_legacy_global_links() {
        let (_tmp, mut conn, default, target) = fresh_db();
        let other = get_or_create_workspace(&mut conn, "other").unwrap();
        let observer = get_or_create_project(&mut conn, &other, "observer", None).unwrap();
        let target_path = "notes/target.md";
        let target_id =
            upsert_page(&mut conn, &page(default, target, target_path, "target")).unwrap();
        let mut source = page(other, observer, "notes/source.md", "source");
        source.links.push(LinkTarget {
            workspace: None,
            project: Some(ai_memory_core::GLOBAL_SCOPE_PROJECT.into()),
            path: PagePath::new(target_path).unwrap(),
            relation: None,
        });
        let source_id = upsert_page(&mut conn, &source).unwrap();
        conn.execute(
            "UPDATE links SET to_workspace = NULL WHERE from_page_id = ?1",
            [source_id.as_bytes()],
        )
        .unwrap();
        let resolved = |conn: &Connection| {
            let blob: Option<Vec<u8>> = conn
                .query_row(
                    "SELECT to_page_id FROM links WHERE from_page_id = ?1",
                    [source_id.as_bytes()],
                    |row| row.get(0),
                )
                .unwrap();
            blob.map(|id| PageId::from_slice(&id).unwrap())
        };
        assert_eq!(resolved(&conn), None);
        rename_project(
            &mut conn,
            &default,
            &target,
            ai_memory_core::GLOBAL_SCOPE_PROJECT,
            None,
        )
        .unwrap();
        assert_eq!(resolved(&conn), Some(target_id));
        rename_project(&mut conn, &default, &target, "scratch", None).unwrap();
        assert_eq!(resolved(&conn), None);
    }

    /// A profile project is found by name and a private one's owner is in its
    /// name: renaming a project onto a profile name, or a profile away, is
    /// refused, and the refused rename changes nothing.
    #[test]
    fn rename_project_refuses_profile_names_both_ways() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        for name in ["_profile", "_profile.00000000000000000000000000000001"] {
            let err = rename_project(&mut conn, &ws, &proj, name, None)
                .expect_err("renaming onto a profile name must be refused");
            assert!(matches!(err, StoreError::InvalidProjectName(_)), "{err:?}");
        }
        let private = get_or_create_project(
            &mut conn,
            &ws,
            "_profile.00000000000000000000000000000002",
            None,
        )
        .unwrap();
        let err = rename_project(&mut conn, &ws, &private, "plain", None)
            .expect_err("renaming a profile away must be refused");
        assert!(matches!(err, StoreError::InvalidProjectName(_)), "{err:?}");
        let name: String = conn
            .query_row(
                "SELECT name FROM projects WHERE id = ?1",
                params![private.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(name, "_profile.00000000000000000000000000000002");
    }

    fn seed_user(conn: &Connection, username: &str) -> ai_memory_core::UserId {
        crate::users::insert_human_user(
            conn,
            &ai_memory_core::NewUser {
                username: username.to_string(),
                name: None,
                email: None,
            },
            ai_memory_core::UserRole::User,
            None,
            false,
        )
        .expect("seed user")
    }

    fn audit_row_for(conn: &Connection, op: &str) -> (i64, Option<Vec<u8>>) {
        conn.query_row(
            "SELECT COUNT(*), MAX(author_id) FROM audit_log WHERE op = ?1",
            [op],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }

    /// Attribution guard: a `purge_project` leaves exactly one `audit_log`
    /// row tagged with the op + the authenticated operator — the
    /// point-in-time answer to "who wiped this project?" (V16's motivating
    /// case). Without the audit call the count would be 0.
    #[test]
    fn audit_log_records_purge_project_with_author() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let author = seed_user(&conn, "alice");

        purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            Some(author),
            false,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect("purge should succeed");

        let (count, op_author) = audit_row_for(&conn, "purge_project");
        assert_eq!(count, 1, "exactly one purge_project audit row");
        assert_eq!(
            op_author.as_deref(),
            Some(&author.as_bytes()[..]),
            "audit row must carry the purging operator"
        );
    }

    /// Open one managed run on `proj` so the purge guard has something to
    /// refuse. Mirrors what `ai-memory run` does on launch.
    fn open_managed_run(
        conn: &mut Connection,
        ws: &ai_memory_core::WorkspaceId,
        proj: &ai_memory_core::ProjectId,
    ) -> crate::workstream::PreparedWorkstreamRun {
        crate::workstream::prepare_run(
            conn,
            &crate::workstream::PrepareWorkstreamRun {
                scope_by_id: false,
                workspace_id: *ws,
                project_id: *proj,
                repo_fingerprint: "repo-fp".to_string(),
                worktree_fingerprint: "worktree-fp".to_string(),
                cwd: "/tmp/checkout".to_string(),
                agent: ai_memory_core::AgentKind::ClaudeCode,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: crate::workstream::WorkstreamSelection::Current,
                lease_owner: "test".to_string(),
            },
            None,
            false,
            false,
        )
        .expect("opening a managed run should succeed")
    }

    /// `workstreams` cascades out of `projects` and `managed_runs` cascades
    /// out of `workstreams`, so purging a project silently tore the lease row
    /// out from under a live agent: its heartbeat then failed with
    /// `409 managed run lease is not active` every 30s and its transcript
    /// never reached the ledger. The purge must refuse instead.
    #[test]
    fn purge_project_refuses_while_a_managed_run_is_active() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        open_managed_run(&mut conn, &ws, &proj);

        let err = purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            false,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect_err("an active managed run must block the purge");

        match err {
            StoreError::ManagedRunActive { count, workstreams } => {
                assert_eq!(count, 1, "one active run");
                assert!(
                    workstreams.contains("default"),
                    "the error names the workstream so the operator can find the session: {workstreams}"
                );
            }
            other => panic!("expected ManagedRunActive, got {other:?}"),
        }

        let survived: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM projects WHERE id = ?1",
                rusqlite::params![&proj.as_bytes()[..]],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(survived, 1, "a refused purge must not delete anything");
    }

    /// `force` is the deliberate override, and the summary must account for
    /// what the cascade took with it — the counters the pre-fix report showed
    /// (`0 pages, 0 sessions, …`) made a scope carrying a live workstream look
    /// safe to delete.
    #[test]
    fn forced_purge_reports_the_workstreams_it_cascaded() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let prepared = open_managed_run(&mut conn, &ws, &proj);

        let summary = purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            true,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect("force purges regardless of the live lease");

        assert_eq!(summary.workstreams_deleted, 1);
        assert_eq!(summary.managed_runs_deleted, 1);
        assert_eq!(
            summary.workstream_ids,
            vec![prepared.workstream_id.to_string()],
            "the raw/workstreams/<id>/ dir is reported for post-commit cleanup"
        );
    }

    /// A crashed wrapper leaves `state = 'active'` behind forever — the only
    /// sweep that flips it to `'expired'` lives in `prepare_run`. Guarding on
    /// the state alone would let one dead session block every future purge of
    /// the project, so the guard must read the lease expiry too.
    #[test]
    fn purge_project_ignores_a_managed_run_whose_lease_expired() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        open_managed_run(&mut conn, &ws, &proj);
        // Simulate the crash: the row still says 'active', but nothing has
        // heartbeated it, so its lease lapsed.
        conn.execute(
            "UPDATE managed_runs SET lease_expires_at = ?1 WHERE state = 'active'",
            rusqlite::params![Timestamp::now().as_microsecond() - 1],
        )
        .unwrap();

        let summary = purge_project(
            &mut conn,
            &ws,
            &proj,
            "default/scratch",
            None,
            false,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .expect("a lapsed lease is not a running agent");

        assert_eq!(summary.workstreams_deleted, 1);
        assert_eq!(summary.managed_runs_deleted, 1);
    }

    /// A `rename_project` writes an attributed audit row, committed
    /// atomically with the rename.
    #[test]
    fn audit_log_records_rename_project_with_author() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let author = seed_user(&conn, "bob");

        rename_project(&mut conn, &ws, &proj, "renamed", Some(author))
            .expect("rename should succeed");

        let (count, op_author) = audit_row_for(&conn, "rename_project");
        assert_eq!(count, 1, "exactly one rename_project audit row");
        assert_eq!(op_author.as_deref(), Some(&author.as_bytes()[..]));
    }

    /// A failed rename (name collision) writes NO audit row — the tx that
    /// wraps the UPDATE + audit rolls back as a unit.
    #[test]
    fn audit_log_omits_rename_project_on_collision() {
        let (_tmp, mut conn, ws, _proj) = fresh_db();
        let author = seed_user(&conn, "carol");
        // Second project whose name we'll collide with.
        let other = get_or_create_project(&mut conn, &ws, "taken", None).unwrap();

        let err = rename_project(&mut conn, &ws, &other, "scratch", Some(author))
            .expect_err("rename onto an existing name must fail");
        assert!(matches!(err, StoreError::ProjectNameTaken(_)));

        let (count, _) = audit_row_for(&conn, "rename_project");
        assert_eq!(count, 0, "a rolled-back rename must leave no audit row");
    }

    /// Deleting an existing page writes ONE attributed `delete_page` audit row
    /// pointing at the deleted page id — the "who deleted the gotcha page?"
    /// case V16 names.
    #[test]
    fn audit_log_records_delete_page_with_author_and_page_id() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let author = seed_user(&conn, "dave");
        let pid = upsert_page(&mut conn, &page(ws, proj, "notes/doomed.md", "body")).unwrap();

        delete_page(
            &mut conn,
            ws,
            proj,
            &PagePath::new("notes/doomed.md").unwrap(),
            Some(author),
        )
        .unwrap();

        let (count, op_author) = audit_row_for(&conn, "delete_page");
        assert_eq!(count, 1, "exactly one delete_page audit row");
        assert_eq!(op_author.as_deref(), Some(&author.as_bytes()[..]));
        let page_id: Option<Vec<u8>> = conn
            .query_row(
                "SELECT page_id FROM audit_log WHERE op = 'delete_page'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            page_id.as_deref(),
            Some(&pid.as_bytes()[..]),
            "audit row must point at the deleted page id"
        );
    }

    /// A delete that matches no row (idempotent no-op) writes NO audit row.
    #[test]
    fn audit_log_omits_delete_page_noop() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        delete_page(
            &mut conn,
            ws,
            proj,
            &PagePath::new("notes/ghost.md").unwrap(),
            None,
        )
        .unwrap();
        let (count, _) = audit_row_for(&conn, "delete_page");
        assert_eq!(count, 0, "a no-op delete must leave no audit row");
    }

    /// Run the reader's exact FTS5 `MATCH` against the real, populated
    /// `pages_fts` index — the path the web search / MCP query take.
    /// Returns the matched paths (and surfaces any FTS5 syntax error as
    /// an `Err`, the way the bug originally manifested).
    fn fts_match_paths(conn: &Connection, raw: &str) -> rusqlite::Result<Vec<String>> {
        let fts_query =
            crate::fts_query::prepare_fts5_query(raw, &crate::fts_query::FtsStopwords::default());
        let mut stmt = conn.prepare(
            "SELECT pages.path \
             FROM pages_fts \
             JOIN pages ON pages.rowid = pages_fts.rowid \
             WHERE pages_fts MATCH ?1 AND pages.is_latest = 1 \
             ORDER BY pages_fts.rank",
        )?;
        let rows = stmt.query_map(params![fts_query], |r| r.get::<_, String>(0))?;
        rows.collect()
    }

    /// End-to-end regression for the dotted-filename search bug (PR #81).
    /// Searching `current.md` used to reach FTS5 **bare** and SQLite
    /// errored with `fts5: syntax error near "."`, so the web UI showed
    /// "No results" and the MCP surfaced the raw error. The string-level
    /// `fts_query` unit tests only proved the *output* was quoted — they
    /// never exercised real FTS5. This drives the actual indexed
    /// `pages_fts` (via `upsert_page` → `path_search` triggers) to prove
    /// the prepared query (a) does not error and (b) matches the page at
    /// `reference/architecture-current.md`. This is the scenario that
    /// would have caught the bug *before* it shipped.
    #[test]
    fn dotted_filename_search_matches_indexed_path() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        upsert_page(
            &mut conn,
            &page(ws, proj, "reference/architecture-current.md", "body text"),
        )
        .unwrap();

        // The prepared query must not error AND must find the page.
        let hits = fts_match_paths(&conn, "current.md")
            .expect("dotted-filename search must not raise an FTS5 syntax error");
        assert!(
            hits.iter()
                .any(|p| p == "reference/architecture-current.md"),
            "search for `current.md` should match the indexed path; got {hits:?}"
        );

        // Guard the sanitizer is load-bearing: the same token reaching
        // FTS5 bare (the pre-fix behaviour) is a hard syntax error.
        let bare = conn
            .prepare("SELECT rowid FROM pages_fts WHERE pages_fts MATCH ?1")
            .unwrap()
            .query_map(params!["current.md"], |r| r.get::<_, i64>(0))
            .and_then(Iterator::collect::<rusqlite::Result<Vec<i64>>>);
        assert!(
            bare.is_err(),
            "raw `current.md` should error in FTS5 — if this passes, the \
             quoting sanitizer is no longer load-bearing and the test above \
             proves nothing"
        );
    }

    /// `title:` must still filter on the title column when its term has
    /// punctuation and has to be quoted.
    #[test]
    fn title_filter_on_punctuated_term_searches_only_titles() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        upsert_page(
            &mut conn,
            &NewPage {
                title: "ai-memory handoff".into(),
                ..page(ws, proj, "notes/titled.md", "unrelated body")
            },
        )
        .unwrap();
        upsert_page(
            &mut conn,
            &page(
                ws,
                proj,
                "notes/mention.md",
                "a body that mentions ai-memory",
            ),
        )
        .unwrap();

        let hits = fts_match_paths(&conn, "title:ai-memory")
            .expect("column-filtered search must not raise an FTS5 syntax error");
        assert_eq!(hits, vec!["notes/titled.md".to_string()]);
    }

    #[test]
    fn grouped_title_filter_searches_only_titles() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        upsert_page(
            &mut conn,
            &NewPage {
                title: "handoff protocol".into(),
                ..page(ws, proj, "notes/titled.md", "unrelated body")
            },
        )
        .unwrap();
        upsert_page(
            &mut conn,
            &page(ws, proj, "notes/mention.md", "a body about the handoff"),
        )
        .unwrap();

        for raw in ["(title:handoff)", "(title:handoff OR title:deploy)"] {
            let hits = fts_match_paths(&conn, raw).unwrap();
            assert_eq!(hits, vec!["notes/titled.md".to_string()], "{raw}");
        }
    }

    /// Regression for the live-found hyphen bug: searching `ui-refresh`
    /// returned nothing in prod even though
    /// `follow-ups/ui-refresh-scroll-restoration.md` exists. The first fix
    /// quoted it as `"ui-refresh"`, which **does not error but also does not
    /// match** the indexed `ui refresh` — only `"ui refresh"` (sub-token
    /// phrase) does. The string-level test can't see this; this drives real
    /// FTS5 against the real `path_search` index. It would have caught the
    /// bug the dotted-only fix left behind.
    #[test]
    fn hyphenated_filename_search_matches_indexed_path() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        upsert_page(
            &mut conn,
            &page(
                ws,
                proj,
                "follow-ups/ui-refresh-scroll-restoration.md",
                "body text",
            ),
        )
        .unwrap();

        let hits = fts_match_paths(&conn, "ui-refresh")
            .expect("hyphenated search must not raise an FTS5 syntax error");
        assert!(
            hits.iter()
                .any(|p| p == "follow-ups/ui-refresh-scroll-restoration.md"),
            "search for `ui-refresh` should match the indexed path; got {hits:?}"
        );

        // Pin the exact FTS5 quirk the fix works around: the keeps-the-hyphen
        // phrase matches nothing, the spaces phrase matches. If this ever
        // flips, the sub-token quoting is no longer load-bearing.
        let count = |q: &str| -> i64 {
            conn.query_row(
                "SELECT count(*) FROM pages_fts WHERE pages_fts MATCH ?1",
                params![q],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            count("\"ui-refresh\""),
            0,
            "kept-hyphen phrase must not match"
        );
        assert_eq!(count("\"ui refresh\""), 1, "sub-token phrase must match");
    }

    /// A prefix search on a hyphenated term (`ai-mem*`) must still be a
    /// prefix search once the token is quoted for its punctuation, and match
    /// both the content token `ai-memory` and the split path index.
    #[test]
    fn prefix_search_on_punctuated_term_matches_content_and_path() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        upsert_page(
            &mut conn,
            &page(ws, proj, "notes/content.md", "we ship ai-memory today"),
        )
        .unwrap();
        upsert_page(
            &mut conn,
            &page(ws, proj, "follow-ups/ui-refresh-scroll.md", "body text"),
        )
        .unwrap();

        let hits = fts_match_paths(&conn, "ai-mem*")
            .expect("prefix search must not raise an FTS5 syntax error");
        assert_eq!(hits, vec!["notes/content.md".to_string()]);

        let hits = fts_match_paths(&conn, "ui-ref*")
            .expect("prefix search must not raise an FTS5 syntax error");
        assert_eq!(hits, vec!["follow-ups/ui-refresh-scroll.md".to_string()]);
    }

    /// Issue #103 legacy heal: the two broad sentinels ($HOME and `/`) are
    /// always NULLed. Here the inputs are non-existent fake paths, so the
    /// nested row is preserved by the multi-user/unmounted safety rule (a
    /// `repo_path` absent on this host is left alone), not merely because it
    /// is non-sentinel -- the filesystem broadening is covered separately by
    /// `heal_catch_all_repo_paths_uses_filesystem_to_judge_catch_alls`.
    #[test]
    fn heal_catch_all_repo_paths_nulls_home_and_root_only() {
        let (_tmp, mut conn, ws, _proj) = fresh_db();

        let read_repo_path = |conn: &Connection, id: &ProjectId| -> Option<String> {
            conn.query_row(
                "SELECT repo_path FROM projects WHERE id = ?1",
                params![id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap()
        };

        let home = get_or_create_project(&mut conn, &ws, "home", Some("/home/tester")).unwrap();
        let root = get_or_create_project(&mut conn, &ws, "root", Some("/")).unwrap();
        let nested =
            get_or_create_project(&mut conn, &ws, "app", Some("/home/tester/projects/app"))
                .unwrap();
        let none = get_or_create_project(&mut conn, &ws, "none", None).unwrap();

        let healed = heal_catch_all_repo_paths(&mut conn, Some("/home/tester")).unwrap();
        assert_eq!(healed, 2, "only the $HOME and `/` rows should be healed");

        assert_eq!(
            read_repo_path(&conn, &home),
            None,
            "$HOME row must be NULLed"
        );
        assert_eq!(read_repo_path(&conn, &root), None, "`/` row must be NULLed");
        assert_eq!(
            read_repo_path(&conn, &nested),
            Some("/home/tester/projects/app".to_string()),
            "nested fake path does not exist on disk, so the safety rule preserves it"
        );
        assert_eq!(read_repo_path(&conn, &none), None, "NULL row stays NULL");

        // Idempotent: a second pass over a healed DB changes nothing.
        assert_eq!(
            heal_catch_all_repo_paths(&mut conn, Some("/home/tester")).unwrap(),
            0,
            "re-running the heal must be a no-op"
        );
    }

    /// Filesystem broadening of the #103 heal: a real cwd captured as a
    /// catch-all (a non-git ancestor like `~/projects`) is NULLed, a real git
    /// work-tree root is preserved, and a path absent on this host is left
    /// alone (multi-user/unmounted safety).
    #[test]
    fn heal_catch_all_repo_paths_uses_filesystem_to_judge_catch_alls() {
        let (_tmp, mut conn, ws, _proj) = fresh_db();
        let fixtures = TempDir::new().unwrap();

        let read_repo_path = |conn: &Connection, id: &ProjectId| -> Option<String> {
            conn.query_row(
                "SELECT repo_path FROM projects WHERE id = ?1",
                params![id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap()
        };

        // Real non-git ancestor (the legacy `~/projects`-style catch-all).
        let non_git = fixtures.path().join("projects");
        std::fs::create_dir_all(&non_git).unwrap();
        let non_git_path = non_git.to_str().unwrap().to_string();
        let non_git_proj =
            get_or_create_project(&mut conn, &ws, "non_git", Some(&non_git_path)).unwrap();

        // Real git work-tree root (legitimate prefix key).
        let git_root = fixtures.path().join("repo");
        std::fs::create_dir_all(git_root.join(".git")).unwrap();
        let git_path = git_root.to_str().unwrap().to_string();
        let git_proj = get_or_create_project(&mut conn, &ws, "git_root", Some(&git_path)).unwrap();

        // Path absent on this host (do NOT create it).
        let gone = fixtures.path().join("gone");
        let gone_path = gone.to_str().unwrap().to_string();
        let gone_proj = get_or_create_project(&mut conn, &ws, "gone", Some(&gone_path)).unwrap();

        let healed = heal_catch_all_repo_paths(&mut conn, None).unwrap();
        assert_eq!(
            healed, 1,
            "only the real non-git catch-all should be healed"
        );

        assert_eq!(
            read_repo_path(&conn, &non_git_proj),
            None,
            "real non-git ancestor must be healed"
        );
        assert_eq!(
            read_repo_path(&conn, &git_proj),
            Some(normalize_repo_path_key(&git_path)),
            "real git work-tree root must be preserved"
        );
        assert_eq!(
            read_repo_path(&conn, &gone_proj),
            Some(normalize_repo_path_key(&gone_path)),
            "path absent on this host must be preserved (multi-user/unmounted safety)"
        );
    }

    #[test]
    fn hook_admission_rejects_cross_owner_fresh_key_without_claiming_it() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let alice = "user:alice";
        let bob = "user:bob";
        let session = hook_session(SessionId::new(), ws, proj, Some(alice));
        begin_session(&mut conn, &session).unwrap();
        let bob_event = hook_observation(&session);

        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &session,
                &bob_event,
                &OwnerFilter::User(bob.into()),
                Some("fresh-key"),
                None,
                None,
            ),
            Err(StoreError::SessionCollision)
        ));
        let observations: u64 = conn
            .query_row("SELECT COUNT(*) FROM observations", [], |row| row.get(0))
            .unwrap();
        let keys: u64 = conn
            .query_row("SELECT COUNT(*) FROM ingest_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!((observations, keys), (0, 0));

        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &session,
                &bob_event,
                &OwnerFilter::User(alice.into()),
                Some("fresh-key"),
                None,
                None,
            )
            .unwrap(),
            HookSessionAdmission::Observation {
                ingest: IngestObservationOutcome::Inserted(_),
                ..
            }
        ));
    }

    // A mid-session `cd` into another project resolves the event to a
    // different (workspace, project) than the session row. Under the default
    // `follow-cwd` routing that is legitimate — the observation belongs in the
    // project it names — so scope difference must NOT be treated as a UUID
    // collision. Guarding it as one silently dropped every cross-project
    // mid-session event (#394 / #396 composition).
    #[test]
    fn cross_project_mid_session_observation_is_admitted_not_dropped() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &session).unwrap();

        // Same session and operator, event resolved into a sibling project.
        let visited = get_or_create_project(&mut conn, &ws, "visited", None).unwrap();
        let mut moved = session.clone();
        moved.project_id = visited;
        let observation = hook_observation(&moved);

        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &moved,
                &observation,
                &OwnerFilter::User("user:alice".into()),
                None,
                None,
                None,
            )
            .unwrap(),
            HookSessionAdmission::Observation {
                ingest: IngestObservationOutcome::Inserted(_),
                ..
            }
        ));

        // It lands in the project it named, and the session row is untouched.
        let landed: Vec<u8> = conn
            .query_row("SELECT project_id FROM observations", [], |row| row.get(0))
            .unwrap();
        assert_eq!(landed.as_slice(), visited.as_bytes());
        let session_project: Vec<u8> = conn
            .query_row(
                "SELECT project_id FROM sessions WHERE id = ?1",
                params![session.id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(session_project.as_slice(), proj.as_bytes());
    }

    // An explicit native move rebinds the live row only when the stored cwd
    // still matches the move's source (compared through `normalize_cwd`), the
    // move is keyed, and the session is open. Every other shape is recorded
    // like any scope-drifted event; only owner/agent mismatch is refused.
    #[test]
    fn native_move_rebinds_live_session_only_from_its_current_cwd() {
        for (case, stored_cwd, from, key, ended, owner, rebinds) in [
            (
                "moves",
                "/repo/alpha",
                "/repo/alpha",
                Some("move"),
                false,
                "user:alice",
                true,
            ),
            (
                "case-folded windows source",
                r"C:\Repo\Alpha",
                "c:/repo/alpha/",
                Some("move"),
                false,
                "user:alice",
                true,
            ),
            (
                "stale source",
                "/repo/alpha",
                "/repo/elsewhere",
                Some("move"),
                false,
                "user:alice",
                false,
            ),
            (
                "unix case differs",
                "/Repo/alpha",
                "/repo/alpha",
                Some("move"),
                false,
                "user:alice",
                false,
            ),
            (
                "unkeyed",
                "/repo/alpha",
                "/repo/alpha",
                None,
                false,
                "user:alice",
                false,
            ),
            (
                "ended",
                "/repo/alpha",
                "/repo/alpha",
                Some("move"),
                true,
                "user:alice",
                false,
            ),
        ] {
            let (_tmp, mut conn, ws, proj) = fresh_db();
            let mut source = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
            source.agent_kind = AgentKind::OpenCode;
            source.cwd = Some(stored_cwd.into());
            begin_session(&mut conn, &source).unwrap();
            if ended {
                end_session(&mut conn, &source.id, None).unwrap();
            }
            let target = get_or_create_project(&mut conn, &ws, "beta", None).unwrap();
            let mut moved = source.clone();
            moved.project_id = target;
            moved.cwd = Some("/repo/beta".into());
            let mut start = hook_observation(&moved);
            start.kind = ObservationKind::SessionStart;
            let owner = OwnerFilter::User(owner.into());
            assert!(
                matches!(
                    admit_hook_session_event(
                        &mut conn,
                        &moved,
                        &start,
                        &owner,
                        key,
                        Some(from),
                        None
                    ),
                    Ok(HookSessionAdmission::Observation {
                        ingest: IngestObservationOutcome::Inserted(_),
                        ..
                    })
                ),
                "{case}: the move event itself is always recorded"
            );
            let (project, cwd): (Vec<u8>, String) = conn
                .query_row(
                    "SELECT project_id, cwd FROM sessions WHERE id = ?1",
                    params![source.id.as_bytes()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            let expected = if rebinds {
                (target, "/repo/beta")
            } else {
                (proj, stored_cwd)
            };
            assert_eq!(
                (project.as_slice(), cwd.as_str()),
                (expected.0.as_bytes().as_slice(), expected.1),
                "{case}"
            );
        }
    }

    #[test]
    fn session_display_name_resets_only_on_a_scope_transfer() {
        let (_tmp, mut conn, ws, source) = fresh_db();
        let target = get_or_create_project(&mut conn, &ws, "beta", None).unwrap();
        let id = SessionId::new();
        let event = |conn: &mut Connection, project, cwd: &str, from, key: &str, name| {
            let mut session = hook_session(id, ws, project, Some("user:alice"));
            session.agent_kind = AgentKind::OpenCode;
            session.cwd = Some(cwd.into());
            let mut start = hook_observation(&session);
            start.kind = ObservationKind::SessionStart;
            admit_hook_session_event(
                conn,
                &session,
                &start,
                &OwnerFilter::User("user:alice".into()),
                Some(key),
                from,
                name,
            )
            .unwrap();
            conn.query_row(
                "SELECT display_name, display_name_updated_ns FROM sessions WHERE id = ?1",
                [id.as_bytes()],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                    ))
                },
            )
            .unwrap()
        };
        let a = ai_memory_core::SessionDisplayName {
            name: "Source only".into(),
            updated_ns: 20,
        };
        let b = ai_memory_core::SessionDisplayName {
            name: "Target only".into(),
            updated_ns: 10,
        };
        event(&mut conn, source, "/alpha", None, "start", Some(&a));
        assert_eq!(
            event(&mut conn, source, "/nested", Some("/alpha"), "within", None),
            (Some(a.name.clone()), Some(20))
        );
        assert_eq!(
            event(&mut conn, target, "/beta", Some("/nested"), "move", None),
            (None, None)
        );
        assert_eq!(
            event(&mut conn, target, "/beta", None, "rename", Some(&b)),
            (Some(b.name.clone()), Some(10))
        );
        assert_eq!(
            event(&mut conn, target, "/beta", Some("/nested"), "move", None),
            (Some(b.name.clone()), Some(10))
        );
    }

    // Identity still wins over a move: a foreign operator's move is refused
    // before anything is written, and a completed move replayed after the
    // session moved back never rebinds it to the stale target.
    #[test]
    fn native_move_rejects_foreign_owner_and_ignores_completed_replay() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let mut source = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        source.agent_kind = AgentKind::OpenCode;
        source.cwd = Some("/repo/alpha".into());
        begin_session(&mut conn, &source).unwrap();
        let target = get_or_create_project(&mut conn, &ws, "beta", None).unwrap();
        let mut moved = source.clone();
        moved.project_id = target;
        moved.cwd = Some("/repo/beta".into());
        let mut start = hook_observation(&moved);
        start.kind = ObservationKind::SessionStart;
        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &moved,
                &start,
                &OwnerFilter::User("user:bob".into()),
                Some("move"),
                Some("/repo/alpha"),
                None
            ),
            Err(StoreError::SessionCollision)
        ));
        let keys: i64 = conn
            .query_row("SELECT COUNT(*) FROM ingest_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(keys, 0, "a refused move must not claim its key");

        let owner = OwnerFilter::User("user:alice".into());
        admit_hook_session_event(
            &mut conn,
            &moved,
            &start,
            &owner,
            Some("move"),
            Some("/repo/alpha"),
            None,
        )
        .unwrap();
        complete_observation_ingest(&mut conn, &target, "move").unwrap();
        let mut back = hook_observation(&source);
        back.kind = ObservationKind::SessionStart;
        admit_hook_session_event(
            &mut conn,
            &source,
            &back,
            &owner,
            Some("return"),
            Some("/repo/beta"),
            None,
        )
        .unwrap();
        complete_observation_ingest(&mut conn, &proj, "return").unwrap();
        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &moved,
                &start,
                &owner,
                Some("move"),
                Some("/repo/alpha"),
                None
            )
            .unwrap(),
            HookSessionAdmission::Observation {
                ingest: IngestObservationOutcome::AlreadyComplete,
                ..
            }
        ));
        let (project, cwd): (Vec<u8>, String) = conn
            .query_row(
                "SELECT project_id, cwd FROM sessions WHERE id = ?1",
                params![source.id.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (project.as_slice(), cwd.as_str()),
            (proj.as_bytes().as_slice(), "/repo/alpha")
        );
    }

    // Identity is still identity: a different operator or a different agent
    // reusing the UUID stays terminal, in the same scope-moved shape as above.
    #[test]
    fn cross_project_events_still_reject_foreign_owner_and_agent() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &session).unwrap();
        let visited = get_or_create_project(&mut conn, &ws, "visited", None).unwrap();

        let mut moved = session.clone();
        moved.project_id = visited;
        let observation = hook_observation(&moved);
        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &moved,
                &observation,
                &OwnerFilter::User("user:bob".into()),
                None,
                None,
                None,
            ),
            Err(StoreError::SessionCollision)
        ));

        let mut other_agent = moved.clone();
        other_agent.agent_kind = AgentKind::ClaudeCode;
        let observation = hook_observation(&other_agent);
        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &other_agent,
                &observation,
                &OwnerFilter::User("user:alice".into()),
                None,
                None,
                None,
            ),
            Err(StoreError::SessionAgentMismatch {
                bound: AgentKind::Codex
            })
        ));

        let observations: u64 = conn
            .query_row("SELECT COUNT(*) FROM observations", [], |row| row.get(0))
            .unwrap();
        assert_eq!(observations, 0, "neither rejection may leave a row");
    }

    // A terminal event naming a different scope is not this session's end, so
    // it is dropped rather than ending someone else's session — preserving the
    // pre-guard `SessionEndDisposition::DropInvalid` arm.
    #[test]
    fn cross_project_session_end_is_dropped_without_ending_the_session() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &session).unwrap();
        let visited = get_or_create_project(&mut conn, &ws, "visited", None).unwrap();

        let mut moved = session.clone();
        moved.project_id = visited;
        let end = session_end_observation(&moved);
        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &moved,
                &end,
                &OwnerFilter::User("user:alice".into()),
                None,
                None,
                None,
            )
            .unwrap(),
            HookSessionAdmission::InvalidScopedEnd
        ));

        let ended: Option<i64> = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![session.id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(ended, None, "a foreign-scope end must not end the session");
        let observations: u64 = conn
            .query_row("SELECT COUNT(*) FROM observations", [], |row| row.get(0))
            .unwrap();
        assert_eq!(observations, 0);
    }

    // A scope-drifted SessionEnd (a marker appeared under a running session)
    // still ends that session, in the scope it was recorded in — but only
    // from the session's own cwd, and never for another operator or agent
    // (invariant #16). Every refused shape leaves the session open and writes
    // nothing.
    #[test]
    fn drifted_session_end_ends_only_the_same_actor_agent_and_cwd() {
        enum Expect {
            Ended,
            Ignored,
            Collision,
        }
        let alice = OwnerFilter::User("user:alice".into());
        let bob = OwnerFilter::User("user:bob".into());
        for (case, stored_cwd, event_cwd, owner, agent, expect) in [
            (
                "same actor, agent and cwd",
                Some("/repo/app"),
                Some("/repo/app/"),
                &alice,
                AgentKind::OpenCode,
                Expect::Ended,
            ),
            (
                "windows case-only cwd drift",
                Some(r"C:\Repo\App"),
                Some("c:/repo/app"),
                &alice,
                AgentKind::OpenCode,
                Expect::Ended,
            ),
            (
                "other agent kinds too",
                Some("/repo/app"),
                Some("/repo/app"),
                &alice,
                AgentKind::Codex,
                Expect::Ended,
            ),
            (
                "different cwd",
                Some("/repo/app"),
                Some("/repo/other"),
                &alice,
                AgentKind::OpenCode,
                Expect::Ignored,
            ),
            (
                "unix case differs",
                Some("/repo/App"),
                Some("/repo/app"),
                &alice,
                AgentKind::OpenCode,
                Expect::Ignored,
            ),
            (
                "event without cwd",
                Some("/repo/app"),
                None,
                &alice,
                AgentKind::OpenCode,
                Expect::Ignored,
            ),
            (
                "session without cwd",
                None,
                Some("/repo/app"),
                &alice,
                AgentKind::OpenCode,
                Expect::Ignored,
            ),
            (
                "other operator",
                Some("/repo/app"),
                Some("/repo/app"),
                &bob,
                AgentKind::OpenCode,
                Expect::Collision,
            ),
            (
                "unattributed caller",
                Some("/repo/app"),
                Some("/repo/app"),
                &OwnerFilter::Unattributed,
                AgentKind::OpenCode,
                Expect::Collision,
            ),
        ] {
            let (_tmp, mut conn, ws, proj) = fresh_db();
            let mut session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
            session.agent_kind = agent;
            session.cwd = stored_cwd.map(Into::into);
            begin_session(&mut conn, &session).unwrap();
            let marker_ws = get_or_create_workspace(&mut conn, "windows").unwrap();
            let marker_proj = get_or_create_project(&mut conn, &marker_ws, "app", None).unwrap();
            let mut drifted = session.clone();
            drifted.workspace_id = marker_ws;
            drifted.project_id = marker_proj;
            drifted.cwd = event_cwd.map(Into::into);
            let end = session_end_observation(&drifted);

            let result =
                admit_hook_session_event(&mut conn, &drifted, &end, owner, Some("end"), None, None);
            let ended: Option<i64> = conn
                .query_row(
                    "SELECT ended_at FROM sessions WHERE id = ?1",
                    params![session.id.as_bytes()],
                    |row| row.get(0),
                )
                .unwrap();
            let landed: Vec<Vec<u8>> = conn
                .prepare("SELECT project_id FROM observations")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            match expect {
                Expect::Ended => {
                    let Ok(HookSessionAdmission::EndOpen {
                        session: admitted, ..
                    }) = result
                    else {
                        panic!("{case}: expected the end to be admitted, got {result:?}");
                    };
                    assert_eq!(
                        (admitted.workspace_id, admitted.project_id),
                        (ws, proj),
                        "{case}"
                    );
                    assert_eq!(landed, vec![proj.as_bytes().to_vec()], "{case}");
                    end_admitted_session(&mut conn, &admitted, None, None).unwrap();
                    let ended: Option<i64> = conn
                        .query_row(
                            "SELECT ended_at FROM sessions WHERE id = ?1",
                            params![session.id.as_bytes()],
                            |row| row.get(0),
                        )
                        .unwrap();
                    assert!(ended.is_some(), "{case}");
                }
                Expect::Ignored => {
                    assert!(
                        matches!(result, Ok(HookSessionAdmission::InvalidScopedEnd)),
                        "{case}: {result:?}"
                    );
                    assert!(ended.is_none() && landed.is_empty(), "{case}");
                }
                Expect::Collision => {
                    assert!(
                        matches!(result, Err(StoreError::SessionCollision)),
                        "{case}: {result:?}"
                    );
                    assert!(ended.is_none() && landed.is_empty(), "{case}");
                }
            }
        }

        // Same operator and cwd, but another agent reusing the id.
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let mut session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        session.agent_kind = AgentKind::OpenCode;
        session.cwd = Some("/repo/app".into());
        begin_session(&mut conn, &session).unwrap();
        let mut drifted = session.clone();
        drifted.project_id = get_or_create_project(&mut conn, &ws, "marker", None).unwrap();
        drifted.agent_kind = AgentKind::ClaudeCode;
        let end = session_end_observation(&drifted);
        assert!(matches!(
            admit_hook_session_event(&mut conn, &drifted, &end, &alice, None, None, None),
            Err(StoreError::SessionAgentMismatch {
                bound: AgentKind::OpenCode
            })
        ));
    }

    #[test]
    fn concurrent_alice_and_bob_events_only_admit_alice_observation() {
        let (tmp, mut conn, ws, proj) = fresh_db();
        let session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &session).unwrap();
        drop(conn);
        let path = tmp.path().join("test.sqlite");
        let gate = Arc::new(std::sync::Barrier::new(2));
        let run = |owner: &'static str, key: &'static str, gate: Arc<std::sync::Barrier>| {
            let path = path.clone();
            let session = session.clone();
            std::thread::spawn(move || {
                let mut conn = Connection::open(path).unwrap();
                conn.pragma_update(None, "busy_timeout", 5_000).unwrap();
                gate.wait();
                admit_hook_session_event(
                    &mut conn,
                    &session,
                    &hook_observation(&session),
                    &OwnerFilter::User(owner.into()),
                    Some(key),
                    None,
                    None,
                )
            })
        };
        let alice = run("user:alice", "alice-key", Arc::clone(&gate));
        let bob = run("user:bob", "bob-key", gate);
        assert!(matches!(
            alice.join().unwrap(),
            Ok(HookSessionAdmission::Observation { .. })
        ));
        assert!(matches!(
            bob.join().unwrap(),
            Err(StoreError::SessionCollision)
        ));

        let conn = Connection::open(path).unwrap();
        let observations: u64 = conn
            .query_row("SELECT COUNT(*) FROM observations", [], |row| row.get(0))
            .unwrap();
        assert_eq!(observations, 1);
    }

    #[test]
    fn hook_admission_rejects_tuple_mismatches_before_mutation() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let other = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        let mut observation = hook_observation(&session);
        observation.project_id = other;

        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &session,
                &observation,
                &OwnerFilter::User("user:alice".into()),
                Some("tuple-key"),
                None,
                None,
            ),
            Err(StoreError::InvalidState(_))
        ));
        let counts: (u64, u64, u64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM sessions), (SELECT COUNT(*) FROM observations), (SELECT COUNT(*) FROM ingest_keys)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(counts, (0, 0, 0));

        let alice_session = hook_session(session.id, ws, proj, Some("user:alice"));
        begin_session(&mut conn, &alice_session).unwrap();
        let mut agent_mismatch = alice_session.clone();
        agent_mismatch.agent_kind = AgentKind::ClaudeCode;
        let observation = hook_observation(&alice_session);
        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &agent_mismatch,
                &observation,
                &OwnerFilter::User("user:alice".into()),
                Some("agent-key"),
                None,
                None,
            ),
            Err(StoreError::SessionAgentMismatch {
                bound: AgentKind::Codex
            })
        ));
        let counts: (u64, u64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM observations), (SELECT COUNT(*) FROM ingest_keys)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(counts, (0, 0));
    }

    #[test]
    fn hook_admission_rejects_unadmitted_new_owner_and_accepts_shared_session() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let owned = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &owned,
                &hook_observation(&owned),
                &OwnerFilter::User("user:bob".into()),
                Some("denied-owner"),
                None,
                None,
            ),
            Err(StoreError::SessionCollision)
        ));
        let counts: (u64, u64, u64) = conn
            .query_row("SELECT (SELECT COUNT(*) FROM sessions), (SELECT COUNT(*) FROM observations), (SELECT COUNT(*) FROM ingest_keys)", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap();
        assert_eq!(counts, (0, 0, 0));

        let shared = hook_session(SessionId::new(), ws, proj, None);
        let admission = admit_hook_session_event(
            &mut conn,
            &shared,
            &hook_observation(&shared),
            &OwnerFilter::User("user:alice".into()),
            None,
            None,
            None,
        )
        .unwrap();
        assert!(admitted_session(admission).owner().is_none());
        let owner: Option<String> = conn
            .query_row(
                "SELECT actor_user FROM sessions WHERE id = ?1",
                params![shared.id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(owner.is_none());

        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &shared,
                &hook_observation(&shared),
                &OwnerFilter::User("user:bob".into()),
                Some("shared-bob"),
                None,
                None,
            )
            .unwrap(),
            HookSessionAdmission::Observation { .. }
        ));
        let owner: Option<String> = conn
            .query_row(
                "SELECT actor_user FROM sessions WHERE id = ?1",
                params![shared.id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(owner.is_none());
    }

    #[test]
    fn open_session_end_admissions_preserve_all_ingest_outcomes() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        for (key, completed, expected_complete) in [
            ("open-inserted", None, false),
            ("open-pending", Some(false), false),
            ("open-complete", Some(true), true),
        ] {
            let session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
            begin_session(&mut conn, &session).unwrap();
            if let Some(completed) = completed {
                seed_ingest_key(&conn, proj, key, completed);
            }
            let admission = admit_hook_session_event(
                &mut conn,
                &session,
                &session_end_observation(&session),
                &OwnerFilter::User("user:alice".into()),
                Some(key),
                None,
                None,
            )
            .unwrap();
            match admission {
                HookSessionAdmission::EndOpen { ingest, .. } if key == "open-inserted" => {
                    assert!(matches!(ingest, IngestObservationOutcome::Inserted(_)));
                }
                HookSessionAdmission::EndOpen { ingest, .. } if key == "open-pending" => {
                    assert_eq!(ingest, IngestObservationOutcome::ResumePending);
                }
                HookSessionAdmission::EndOpen { ingest, .. } if expected_complete => {
                    assert_eq!(ingest, IngestObservationOutcome::AlreadyComplete);
                }
                other => panic!("unexpected open SessionEnd admission: {other:?}"),
            }
        }
    }

    #[test]
    fn reend_session_end_admissions_preserve_all_ingest_outcomes() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        for (key, completed, expected_complete) in [
            ("reend-inserted", None, false),
            ("reend-pending", Some(false), false),
            ("reend-complete", Some(true), true),
        ] {
            let session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
            begin_session(&mut conn, &session).unwrap();
            end_session(&mut conn, &session.id, None).unwrap();
            insert_observation(&mut conn, &hook_observation(&session)).unwrap();
            if let Some(completed) = completed {
                seed_ingest_key(&conn, proj, key, completed);
            }
            let admission = admit_hook_session_event(
                &mut conn,
                &session,
                &session_end_observation(&session),
                &OwnerFilter::User("user:alice".into()),
                Some(key),
                None,
                None,
            )
            .unwrap();
            match admission {
                HookSessionAdmission::ReEnd { ingest, .. } if key == "reend-inserted" => {
                    assert!(matches!(ingest, IngestObservationOutcome::Inserted(_)));
                }
                HookSessionAdmission::ReEnd { ingest, .. } if key == "reend-pending" => {
                    assert_eq!(ingest, IngestObservationOutcome::ResumePending);
                }
                HookSessionAdmission::ReEnd { ingest, .. } if expected_complete => {
                    assert_eq!(ingest, IngestObservationOutcome::AlreadyComplete);
                }
                other => panic!("unexpected re-end SessionEnd admission: {other:?}"),
            }
        }
    }

    #[test]
    fn missing_session_end_creates_no_session_key_or_observation() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &session,
                &session_end_observation(&session),
                &OwnerFilter::User("user:alice".into()),
                Some("missing-end"),
                None,
                None,
            )
            .unwrap(),
            HookSessionAdmission::InvalidMissingEnd
        ));
        let counts: (u64, u64, u64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM sessions), (SELECT COUNT(*) FROM observations), (SELECT COUNT(*) FROM ingest_keys)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(counts, (0, 0, 0));
    }

    #[test]
    fn ordinary_observation_already_complete_remains_observation_admission() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        begin_session(&mut conn, &session).unwrap();
        seed_ingest_key(&conn, proj, "ordinary-complete", true);
        assert!(matches!(
            admit_hook_session_event(
                &mut conn,
                &session,
                &hook_observation(&session),
                &OwnerFilter::User("user:alice".into()),
                Some("ordinary-complete"),
                None,
                None,
            )
            .unwrap(),
            HookSessionAdmission::Observation {
                ingest: IngestObservationOutcome::AlreadyComplete,
                ..
            }
        ));
    }

    #[test]
    fn admitted_guard_revalidates_and_lifecycle_preserves_handoff_release_audit() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let session = hook_session(SessionId::new(), ws, proj, Some("user:alice"));
        let guard = admitted_session(
            admit_hook_session_event(
                &mut conn,
                &session,
                &hook_observation(&session),
                &OwnerFilter::User("user:alice".into()),
                None,
                None,
                None,
            )
            .unwrap(),
        );
        conn.execute(
            "DELETE FROM sessions WHERE id = ?1",
            params![session.id.as_bytes()],
        )
        .unwrap();
        assert!(matches!(
            end_admitted_session(&mut conn, &guard, None, None),
            Err(StoreError::SessionCollision)
        ));
        begin_session(&mut conn, &session).unwrap();
        conn.execute(
            "UPDATE sessions SET actor_user = 'user:bob' WHERE id = ?1",
            params![session.id.as_bytes()],
        )
        .unwrap();
        assert!(matches!(
            end_admitted_lifecycle_only_session(&mut conn, &guard, None),
            Err(StoreError::SessionCollision)
        ));
        let handoff = NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: Some(session.id),
            from_agent: AgentKind::Codex,
            to_agent: None,
            cwd: None,
            summary: "x".into(),
            open_questions: vec![],
            next_steps: vec![],
            files_touched: vec![],
            owner_user: Some("user:alice".into()),
        };
        assert!(matches!(
            end_admitted_session_with_handoff(&mut conn, &guard, None, &handoff, None),
            Err(StoreError::SessionCollision)
        ));

        let receiver = hook_session(SessionId::new(), ws, proj, None);
        let mut lifecycle_observation = hook_observation(&receiver);
        lifecycle_observation.kind = ObservationKind::SessionStart;
        let receiver_guard = admitted_session(
            admit_hook_session_event(
                &mut conn,
                &receiver,
                &lifecycle_observation,
                &OwnerFilter::User("user:alice".into()),
                None,
                None,
                None,
            )
            .unwrap(),
        );
        let handoff = NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: None,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: None,
            summary: "x".into(),
            open_questions: vec![],
            next_steps: vec![],
            files_touched: vec![],
            owner_user: None,
        };
        let handoff_id = insert_handoff(&mut conn, &handoff).unwrap();
        let mut acceptance = handoff_acceptance(handoff_id, ws, proj);
        acceptance.accepting_session = Some(receiver.id);
        assert!(accept_handoff(&mut conn, &acceptance).unwrap());
        assert_eq!(
            end_admitted_lifecycle_only_session(&mut conn, &receiver_guard, None).unwrap(),
            LifecycleOnlyEndOutcome::Ended {
                reopened_handoff: Some(handoff_id)
            }
        );
        assert_eq!(audit_row_for(&conn, "release_lifecycle_only_handoff").0, 1);
    }

    /// Token-cost visibility: the harness reports cumulative totals,
    /// not deltas, so a later report must only ever raise a stored column,
    /// never lower it — a replayed or out-of-order hook delivery is
    /// therefore harmless. `model` only updates when the new report
    /// actually names one.
    #[test]
    fn upsert_session_usage_keeps_the_max_per_column() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let session = hook_session(SessionId::new(), ws, proj, None);
        begin_session(&mut conn, &session).unwrap();

        upsert_session_usage(
            &conn,
            &NewSessionUsage {
                session_id: session.id,
                input_tokens: 100,
                output_tokens: 50,
                cache_write_tokens: 10,
                cache_read_tokens: 5,
                model: Some("claude-sonnet-5".into()),
            },
        )
        .unwrap();

        // A stale, smaller report (e.g. a retried older delivery) must not
        // lower any column, and an absent model must not blank the stored one.
        upsert_session_usage(
            &conn,
            &NewSessionUsage {
                session_id: session.id,
                input_tokens: 10,
                output_tokens: 5,
                cache_write_tokens: 1,
                cache_read_tokens: 0,
                model: None,
            },
        )
        .unwrap();

        let (input, output, cache_write, cache_read, model): (i64, i64, i64, i64, String) = conn
            .query_row(
                "SELECT input_tokens, output_tokens, cache_write_tokens, cache_read_tokens, model \
                 FROM session_usage WHERE session_id = ?1",
                params![session.id.as_bytes()],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!((input, output, cache_write, cache_read), (100, 50, 10, 5));
        assert_eq!(model, "claude-sonnet-5");

        // A genuinely larger later report raises every column and updates
        // the model.
        upsert_session_usage(
            &conn,
            &NewSessionUsage {
                session_id: session.id,
                input_tokens: 200,
                output_tokens: 80,
                cache_write_tokens: 20,
                cache_read_tokens: 15,
                model: Some("claude-opus-5-5".into()),
            },
        )
        .unwrap();
        let (input, model): (i64, String) = conn
            .query_row(
                "SELECT input_tokens, model FROM session_usage WHERE session_id = ?1",
                params![session.id.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(input, 200);
        assert_eq!(model, "claude-opus-5-5");
    }

    /// `session_usage` cascades with its session (V91), same as
    /// `page_evidence` does with its page (V63) — usage never outlives the
    /// session it measures.
    #[test]
    fn upsert_session_usage_cascades_on_session_purge() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let session = hook_session(SessionId::new(), ws, proj, None);
        begin_session(&mut conn, &session).unwrap();
        upsert_session_usage(
            &conn,
            &NewSessionUsage {
                session_id: session.id,
                input_tokens: 1,
                output_tokens: 1,
                cache_write_tokens: 0,
                cache_read_tokens: 0,
                model: None,
            },
        )
        .unwrap();

        purge_session(
            &mut conn,
            ws,
            proj,
            session.id,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();

        let rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM session_usage WHERE session_id = ?1",
                params![session.id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0);
    }

    /// Safety-net sweep: only a session quiet since before
    /// the cutoff gets closed, an already-ended session is left untouched,
    /// and no consolidation is ever implied (`summary_page_id` stays NULL).
    #[test]
    fn close_abandoned_sessions_only_closes_stale_open_sessions() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let now = Timestamp::now().as_microsecond();
        let one_day_us = 24 * 60 * 60 * 1_000_000;

        let stale = hook_session(SessionId::new(), ws, proj, None);
        begin_session(&mut conn, &stale).unwrap();
        conn.execute(
            "UPDATE sessions SET started_at = ?1 WHERE id = ?2",
            params![now - 3 * one_day_us, stale.id.as_bytes()],
        )
        .unwrap();

        let fresh = hook_session(SessionId::new(), ws, proj, None);
        begin_session(&mut conn, &fresh).unwrap();
        conn.execute(
            "UPDATE sessions SET started_at = ?1 WHERE id = ?2",
            params![now - one_day_us / 2, fresh.id.as_bytes()],
        )
        .unwrap();

        let already_ended = hook_session(SessionId::new(), ws, proj, None);
        begin_session(&mut conn, &already_ended).unwrap();
        conn.execute(
            "UPDATE sessions SET started_at = ?1 WHERE id = ?2",
            params![now - 3 * one_day_us, already_ended.id.as_bytes()],
        )
        .unwrap();
        end_session(&mut conn, &already_ended.id, None).unwrap();
        let already_ended_at_before: i64 = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![already_ended.id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();

        let cutoff_us = now - one_day_us;
        let closed = close_abandoned_sessions(&mut conn, cutoff_us).unwrap();
        assert_eq!(closed, 1, "only the stale open session must close");

        let (ended_at, summary_page_id): (Option<i64>, Option<Vec<u8>>) = conn
            .query_row(
                "SELECT ended_at, summary_page_id FROM sessions WHERE id = ?1",
                params![stale.id.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(ended_at.is_some(), "stale session must be closed");
        assert!(
            summary_page_id.is_none(),
            "the safety net must never imply consolidation happened"
        );

        let fresh_ended_at: Option<i64> = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![fresh.id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            fresh_ended_at.is_none(),
            "a recently-started session must stay open"
        );

        let already_ended_at_after: i64 = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![already_ended.id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            already_ended_at_after, already_ended_at_before,
            "an already-ended session's ended_at must be left exactly as it was"
        );
    }

    /// Whether the sweep parked the session's claim (the sweep's marker
    /// error, not a review failure).
    fn sweep_parked(conn: &Connection, session: &NewSession) -> bool {
        conn.query_row(
            "SELECT EXISTS( \
                     SELECT 1 FROM auto_improve_scheduler_claims \
                     WHERE session_id = ?1 AND last_error = ?2 \
                 )",
            params![
                session.id.as_bytes(),
                crate::auto_improve::ABANDONED_SWEEP_CLAIM_ERROR
            ],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
    }

    /// Another receiver can take the baton after startup selected it. The
    /// late accept returns `false` and its transaction still commits, so the
    /// marker has to survive: nothing was delivered, and removing it would
    /// let a later idle-end queue the swept generation for review.
    #[test]
    fn refused_handoff_accept_keeps_the_sweep_marker() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let now = Timestamp::now().as_microsecond();
        let hour = 3_600_000_000;
        let mut session = hook_session(SessionId::new(), ws, proj, None);
        session.agent_kind = AgentKind::Grok;
        session.occurred_at = Some(now - 49 * hour);
        begin_session(&mut conn, &session).unwrap();
        assert_eq!(
            close_abandoned_sessions(&mut conn, now - 48 * hour).unwrap(),
            1
        );

        let id = insert_handoff(
            &mut conn,
            &NewHandoff {
                workspace_id: ws,
                project_id: proj,
                from_session_id: None,
                from_agent: AgentKind::Grok,
                to_agent: None,
                cwd: None,
                summary: "already taken".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();
        assert!(accept_handoff(&mut conn, &handoff_acceptance(id, ws, proj)).unwrap());

        let mut late = handoff_acceptance(id, ws, proj);
        late.accepting_agent = AgentKind::Grok;
        late.accepting_session = Some(session.id);
        assert!(!accept_handoff(&mut conn, &late).unwrap());

        assert!(
            sweep_parked(&conn, &session),
            "a refused accept must keep the sweep's marker"
        );
    }

    /// A claim row the way an operator or the scheduler would read it: the
    /// project it is keyed to, what it last failed with, and how many times
    /// it was tried.
    fn claim_row(conn: &Connection, session: SessionId) -> (ProjectId, String, u32) {
        let (bytes, last_error, attempts): (Vec<u8>, Option<String>, u32) = conn
            .query_row(
                "SELECT project_id, last_error, attempts FROM auto_improve_scheduler_claims \
                 WHERE session_id = ?1",
                params![session.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("the claim row must exist");
        (
            ProjectId::from_slice(&bytes).expect("the claim's project id must be a valid id"),
            last_error.expect("the claim carries its last error"),
            attempts,
        )
    }

    /// A claim is keyed to the session's project. If reorg moved the session
    /// but left the claim behind, a later hollow-project sweep would delete
    /// the now-empty source project and the claim would cascade away with it
    /// — a session the abandoned-session sweep parked would become
    /// reviewable again. The sweep's parked claim and a genuine failure's
    /// claim must both move with the session, keeping `attempts` and
    /// `last_error` intact. A plan that names another workspace must move
    /// nothing, claim included.
    #[test]
    fn reorg_moves_a_parked_claim_with_its_session() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        let now = Timestamp::now().as_microsecond();
        let hour = 3_600_000_000;
        let dest = get_or_create_project(&mut conn, &ws, "reorg-dest", None).unwrap();

        // One session the abandoned-session sweep just parked.
        let swept = SessionId::new();
        let mut swept_session = hook_session(swept, ws, proj, None);
        swept_session.occurred_at = Some(now - 49 * hour);
        begin_session(&mut conn, &swept_session).unwrap();
        assert_eq!(
            close_abandoned_sessions(&mut conn, now - 48 * hour).unwrap(),
            1
        );
        let (swept_project, swept_error, swept_attempts) = claim_row(&conn, swept);
        assert_eq!(
            swept_project, proj,
            "the claim starts on the session's project"
        );
        assert_eq!(
            swept_error,
            crate::auto_improve::ABANDONED_SWEEP_CLAIM_ERROR
        );
        assert_eq!(
            swept_attempts,
            crate::auto_improve::AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS
        );

        // One session whose claim carries a genuine review failure — the
        // sweep's un-park must never touch it, so reorg has to keep it.
        let failed = SessionId::new();
        begin_session(&mut conn, &hook_session(failed, ws, proj, None)).unwrap();
        conn.execute(
            "INSERT INTO auto_improve_scheduler_claims \
             (workspace_id, project_id, session_id, claimed_at, attempts, last_error, last_failed_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?4)",
            params![
                ws.as_bytes(),
                proj.as_bytes(),
                failed.as_bytes(),
                now,
                2u32,
                "auto-improve failed: class=provider status=500"
            ],
        )
        .unwrap();

        // The control session: a plan that names another workspace must not
        // move it, nor the claim keyed to it.
        let foreign = SessionId::new();
        begin_session(&mut conn, &hook_session(foreign, ws, proj, None)).unwrap();
        conn.execute(
            "INSERT INTO auto_improve_scheduler_claims \
             (workspace_id, project_id, session_id, claimed_at, attempts, last_error, last_failed_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?4)",
            params![
                ws.as_bytes(),
                proj.as_bytes(),
                foreign.as_bytes(),
                now,
                1u32,
                "auto-improve failed: class=provider status=429"
            ],
        )
        .unwrap();

        let summary = reorg_sessions(&mut conn, &ws, &[(swept, dest), (failed, dest)]).unwrap();
        assert_eq!(summary.sessions_moved, 2);

        let (project, error, attempts) = claim_row(&conn, swept);
        assert_eq!(project, dest, "the parked claim must follow the session");
        assert_eq!(
            error, swept_error,
            "the sweep's marker must survive the move"
        );
        assert_eq!(
            attempts, swept_attempts,
            "the parked attempts must survive the move"
        );

        let (project, error, attempts) = claim_row(&conn, failed);
        assert_eq!(
            project, dest,
            "a genuine failure's claim must follow the session"
        );
        assert_eq!(error, "auto-improve failed: class=provider status=500");
        assert_eq!(attempts, 2, "the failure's attempts must survive the move");

        // Adversarial control: a plan naming another workspace must leave
        // the foreign session and its claim where they were.
        let other_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let other_dest = get_or_create_project(&mut conn, &other_ws, "reorg-dest", None).unwrap();
        let summary = reorg_sessions(&mut conn, &other_ws, &[(foreign, other_dest)]).unwrap();
        assert_eq!(
            summary.sessions_moved, 0,
            "a plan naming another workspace must not move the session"
        );
        let (project, error, attempts) = claim_row(&conn, foreign);
        assert_eq!(
            project, proj,
            "the claim must stay with the session's real project"
        );
        assert_eq!(error, "auto-improve failed: class=provider status=429");
        assert_eq!(attempts, 1);
    }

    /// A Grok session the sweep closed is reopened by a handoff accept, gains
    /// new work, and is then ended by a substantive idle-end — a path that
    /// never goes through `end_session_row`, so only the reopen's delete of
    /// the sweep's marker keeps the new generation claimable for scheduled
    /// review. The claim must be accepted and the marker must be gone.
    #[test]
    fn grok_reopened_by_handoff_after_sweep_is_claimable_after_idle_end() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        crate::auto_improve::ensure_scheduler_state(&conn, ws, proj).unwrap();
        let now = Timestamp::now().as_microsecond();
        let hour = 3_600_000_000;
        // The watermark sits behind the new end, so the claim is past it.
        conn.execute(
            "UPDATE auto_improve_scheduler_state SET watermark_ended_at = ?1",
            params![now - 2 * hour],
        )
        .unwrap();

        let mut session = hook_session(SessionId::new(), ws, proj, None);
        session.agent_kind = AgentKind::Grok;
        session.occurred_at = Some(now - 49 * hour);
        begin_session(&mut conn, &session).unwrap();
        let mut obs = hook_observation(&session);
        obs.occurred_at = session.occurred_at;
        insert_observation(&mut conn, &obs).unwrap();

        assert_eq!(
            close_abandoned_sessions(&mut conn, now - 48 * hour).unwrap(),
            1
        );
        assert!(
            sweep_parked(&conn, &session),
            "the sweep must park the claim"
        );

        // The real reopen path: accept a handoff into the ended Grok session.
        let id = insert_handoff(
            &mut conn,
            &NewHandoff {
                workspace_id: ws,
                project_id: proj,
                from_session_id: None,
                from_agent: AgentKind::Grok,
                to_agent: None,
                cwd: None,
                summary: "resume the stale work".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();
        let mut acceptance = handoff_acceptance(id, ws, proj);
        acceptance.accepting_agent = AgentKind::Grok;
        acceptance.accepting_session = Some(session.id);
        assert!(
            accept_handoff(&mut conn, &acceptance).unwrap(),
            "a Grok restart must accept the handoff into the ended session"
        );
        assert!(
            !sweep_parked(&conn, &session),
            "the reopen must clear the sweep's marker"
        );

        // New work, then a substantive idle-end (the path that never goes
        // through `end_session_row`).
        for i in 0..3 {
            let mut o = hook_observation(&session);
            o.occurred_at = Some(now - 3_600_000 + i * 60_000);
            insert_observation(&mut conn, &o).unwrap();
        }
        let page_id = upsert_page(
            &mut conn,
            &page(
                ws,
                proj,
                &format!("sessions/{}.md", session.id),
                "new resumed work",
            ),
        )
        .unwrap();
        let (count, last_activity_us) = conn
            .query_row(
                "SELECT COUNT(*), MAX(created_at) FROM observations WHERE session_id = ?1",
                params![session.id.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let results = idle_end_sessions(
            &mut conn,
            &[IdleEndCandidate {
                session_id: session.id,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::Grok,
                action: IdleEndAction::Substantive {
                    expected_page_id: page_id,
                    observation_count: count,
                    now_us: now,
                    last_activity_us,
                },
            }],
            true,
        )
        .unwrap();
        assert_eq!(results, vec![IdleEndResult::EndedSubstantive]);

        let ended: i64 = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![session.id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            crate::auto_improve::claim_scheduler_session(&mut conn, ws, proj, session.id, ended)
                .unwrap(),
            "the resumed generation must be claimable for scheduled review"
        );
        assert!(!sweep_parked(&conn, &session));
    }

    /// Control for the reopen un-park: the same sequence with no sweep at all
    /// also accepts the scheduler claim.
    #[test]
    fn grok_reopened_by_handoff_without_sweep_is_claimable_after_idle_end() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        crate::auto_improve::ensure_scheduler_state(&conn, ws, proj).unwrap();
        let now = Timestamp::now().as_microsecond();
        let hour = 3_600_000_000;
        conn.execute(
            "UPDATE auto_improve_scheduler_state SET watermark_ended_at = ?1",
            params![now - 2 * hour],
        )
        .unwrap();

        let mut session = hook_session(SessionId::new(), ws, proj, None);
        session.agent_kind = AgentKind::Grok;
        begin_session(&mut conn, &session).unwrap();
        insert_observation(&mut conn, &hook_observation(&session)).unwrap();
        end_session(&mut conn, &session.id, None).unwrap();
        assert!(
            !sweep_parked(&conn, &session),
            "no sweep ran; no marker may exist"
        );

        let id = insert_handoff(
            &mut conn,
            &NewHandoff {
                workspace_id: ws,
                project_id: proj,
                from_session_id: None,
                from_agent: AgentKind::Grok,
                to_agent: None,
                cwd: None,
                summary: "resume the stale work".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();
        let mut acceptance = handoff_acceptance(id, ws, proj);
        acceptance.accepting_agent = AgentKind::Grok;
        acceptance.accepting_session = Some(session.id);
        assert!(accept_handoff(&mut conn, &acceptance).unwrap());

        for i in 0..3 {
            let mut o = hook_observation(&session);
            o.occurred_at = Some(now - 3_600_000 + i * 60_000);
            insert_observation(&mut conn, &o).unwrap();
        }
        let page_id = upsert_page(
            &mut conn,
            &page(
                ws,
                proj,
                &format!("sessions/{}.md", session.id),
                "new resumed work",
            ),
        )
        .unwrap();
        let (count, last_activity_us) = conn
            .query_row(
                "SELECT COUNT(*), MAX(created_at) FROM observations WHERE session_id = ?1",
                params![session.id.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let results = idle_end_sessions(
            &mut conn,
            &[IdleEndCandidate {
                session_id: session.id,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::Grok,
                action: IdleEndAction::Substantive {
                    expected_page_id: page_id,
                    observation_count: count,
                    now_us: now,
                    last_activity_us,
                },
            }],
            true,
        )
        .unwrap();
        assert_eq!(results, vec![IdleEndResult::EndedSubstantive]);

        let ended: i64 = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![session.id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            crate::auto_improve::claim_scheduler_session(&mut conn, ws, proj, session.id, ended)
                .unwrap(),
            "the control generation must be claimable too"
        );
    }

    /// The reopen must not over-delete: a claim parked by a genuine review
    /// failure survives the handoff reopen with its `last_error` and its
    /// attempt count intact.
    #[test]
    fn grok_reopened_by_handoff_keeps_a_real_failure_claim() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        crate::auto_improve::ensure_scheduler_state(&conn, ws, proj).unwrap();
        let now = Timestamp::now().as_microsecond();
        let hour = 3_600_000_000;
        conn.execute(
            "UPDATE auto_improve_scheduler_state SET watermark_ended_at = ?1",
            params![now - 2 * hour],
        )
        .unwrap();

        let mut session = hook_session(SessionId::new(), ws, proj, None);
        session.agent_kind = AgentKind::Grok;
        begin_session(&mut conn, &session).unwrap();
        insert_observation(&mut conn, &hook_observation(&session)).unwrap();
        end_session(&mut conn, &session.id, None).unwrap();
        let ended: i64 = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![session.id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            crate::auto_improve::claim_scheduler_session(&mut conn, ws, proj, session.id, ended)
                .unwrap()
        );
        let error = "auto-improve failed: class=provider status=500";
        let attempts =
            crate::auto_improve::record_claim_failure(&conn, ws, proj, session.id, error).unwrap();
        assert_eq!(attempts, 1);
        let before: (String, i64) = conn
            .query_row(
                "SELECT last_error, attempts FROM auto_improve_scheduler_claims WHERE session_id = ?1",
                params![session.id.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();

        let id = insert_handoff(
            &mut conn,
            &NewHandoff {
                workspace_id: ws,
                project_id: proj,
                from_session_id: None,
                from_agent: AgentKind::Grok,
                to_agent: None,
                cwd: None,
                summary: "resume the stale work".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();
        let mut acceptance = handoff_acceptance(id, ws, proj);
        acceptance.accepting_agent = AgentKind::Grok;
        acceptance.accepting_session = Some(session.id);
        assert!(accept_handoff(&mut conn, &acceptance).unwrap());

        let after: (String, i64) = conn
            .query_row(
                "SELECT last_error, attempts FROM auto_improve_scheduler_claims WHERE session_id = ?1",
                params![session.id.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            after, before,
            "a real-failure claim must survive the reopen"
        );
    }

    /// A second sweep over a reopened session parks it again: the claim was
    /// deleted by the reopen, so the sweep's `ON CONFLICT … DO NOTHING` has
    /// nothing to preserve and the marker comes back — with the session out
    /// of the scheduler's reach again.
    #[test]
    fn grok_reopened_by_handoff_is_reparked_by_a_second_sweep() {
        let (_tmp, mut conn, ws, proj) = fresh_db();
        crate::auto_improve::ensure_scheduler_state(&conn, ws, proj).unwrap();
        let now = Timestamp::now().as_microsecond();
        let hour = 3_600_000_000;

        let mut session = hook_session(SessionId::new(), ws, proj, None);
        session.agent_kind = AgentKind::Grok;
        session.occurred_at = Some(now - 49 * hour);
        begin_session(&mut conn, &session).unwrap();
        let mut obs = hook_observation(&session);
        obs.occurred_at = session.occurred_at;
        insert_observation(&mut conn, &obs).unwrap();

        assert_eq!(
            close_abandoned_sessions(&mut conn, now - 48 * hour).unwrap(),
            1
        );
        assert!(sweep_parked(&conn, &session));

        let id = insert_handoff(
            &mut conn,
            &NewHandoff {
                workspace_id: ws,
                project_id: proj,
                from_session_id: None,
                from_agent: AgentKind::Grok,
                to_agent: None,
                cwd: None,
                summary: "resume the stale work".into(),
                open_questions: vec![],
                next_steps: vec![],
                files_touched: vec![],
                owner_user: None,
            },
        )
        .unwrap();
        let mut acceptance = handoff_acceptance(id, ws, proj);
        acceptance.accepting_agent = AgentKind::Grok;
        acceptance.accepting_session = Some(session.id);
        assert!(accept_handoff(&mut conn, &acceptance).unwrap());
        assert!(
            !sweep_parked(&conn, &session),
            "the reopen must clear the marker"
        );

        // No new work: the session is stale again and the second sweep closes
        // and re-parks it.
        assert_eq!(
            close_abandoned_sessions(&mut conn, now - 48 * hour).unwrap(),
            1
        );
        assert!(
            sweep_parked(&conn, &session),
            "the second sweep must park the reopened session again"
        );
        let ended: i64 = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![session.id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            !crate::auto_improve::claim_scheduler_session(&mut conn, ws, proj, session.id, ended)
                .unwrap(),
            "the re-parked session must stay out of the scheduler queue"
        );
    }

    /// The map-reduce checkpoint key is the full typed scope. Even an
    /// identical fingerprint under another workspace, project or session
    /// must be invisible to both load and clear.
    #[test]
    fn consolidation_chunk_progress_is_scoped_per_workspace_project_session() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::migrations::run(&mut conn).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        let ws = get_or_create_workspace(&mut conn, "ws-own").unwrap();
        let ws_other = get_or_create_workspace(&mut conn, "ws-other").unwrap();
        let proj = get_or_create_project(&mut conn, &ws, "proj-own", None).unwrap();
        let proj_other = get_or_create_project(&mut conn, &ws, "proj-other", None).unwrap();
        let proj_ws_other =
            get_or_create_project(&mut conn, &ws_other, "proj-ws-other", None).unwrap();
        let make_session = |conn: &mut Connection, w: WorkspaceId, p: ProjectId| {
            let sid = ai_memory_core::SessionId::new();
            begin_session(
                conn,
                &NewSession {
                    occurred_at: None,
                    id: sid,
                    workspace_id: w,
                    project_id: p,
                    agent_kind: AgentKind::Codex,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                },
            )
            .unwrap();
            sid
        };
        let session = make_session(&mut conn, ws, proj);
        let foreign = [
            (
                ws_other,
                proj_ws_other,
                make_session(&mut conn, ws_other, proj_ws_other),
            ),
            (ws, proj_other, make_session(&mut conn, ws, proj_other)),
            (ws, proj, make_session(&mut conn, ws, proj)),
        ];
        for (other_ws, other_proj, other_session) in &foreign {
            record_consolidation_chunk(
                &conn,
                other_ws,
                other_proj,
                other_session,
                "same-fingerprint",
                "foreign stage",
            )
            .unwrap();
        }
        record_consolidation_chunk(&conn, &ws, &proj, &session, "same-fingerprint", "own stage")
            .unwrap();
        let loaded = load_consolidation_chunks(&conn, &ws, &proj, &session).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].extraction_json, "own stage");
        clear_consolidation_chunks(&conn, &ws, &proj, &session).unwrap();
        assert!(
            load_consolidation_chunks(&conn, &ws, &proj, &session)
                .unwrap()
                .is_empty()
        );
        for (other_ws, other_proj, other_session) in &foreign {
            let rows =
                load_consolidation_chunks(&conn, other_ws, other_proj, other_session).unwrap();
            assert_eq!(rows.len(), 1, "a foreign scope must keep its own row");
            assert_eq!(rows[0].extraction_json, "foreign stage");
        }
    }

    #[test]
    fn purge_clears_consolidation_chunk_progress_for_session_project_and_workspace() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::migrations::run(&mut conn).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();

        let ws1 = get_or_create_workspace(&mut conn, "ws-1").unwrap();
        let ws2 = get_or_create_workspace(&mut conn, "ws-2").unwrap();
        let proj1a = get_or_create_project(&mut conn, &ws1, "proj-1a", None).unwrap();
        let proj1b = get_or_create_project(&mut conn, &ws1, "proj-1b", None).unwrap();
        let proj2 = get_or_create_project(&mut conn, &ws2, "proj-2", None).unwrap();

        let make_session = |conn: &mut Connection, w: WorkspaceId, p: ProjectId| {
            let sid = ai_memory_core::SessionId::new();
            begin_session(
                conn,
                &NewSession {
                    occurred_at: None,
                    id: sid,
                    workspace_id: w,
                    project_id: p,
                    agent_kind: AgentKind::Codex,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                },
            )
            .unwrap();
            record_consolidation_chunk(conn, &w, &p, &sid, "fp-1", "{\"extractions\":[]}").unwrap();
            sid
        };

        let s1 = make_session(&mut conn, ws1, proj1a);
        let s2 = make_session(&mut conn, ws1, proj1a);
        let s3 = make_session(&mut conn, ws1, proj1b);
        let s4 = make_session(&mut conn, ws2, proj2);

        // 1. Session purge removes only s1's chunk progress.
        purge_session(
            &mut conn,
            ws1,
            proj1a,
            s1,
            None,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        assert!(
            load_consolidation_chunks(&conn, &ws1, &proj1a, &s1)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            load_consolidation_chunks(&conn, &ws1, &proj1a, &s2)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            load_consolidation_chunks(&conn, &ws1, &proj1b, &s3)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            load_consolidation_chunks(&conn, &ws2, &proj2, &s4)
                .unwrap()
                .len(),
            1
        );

        // 2. Project purge removes s2's chunk progress, leaving sibling project and workspace intact.
        purge_project(
            &mut conn,
            &ws1,
            &proj1a,
            "ws-1/proj-1a",
            None,
            true,
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .unwrap();
        assert!(
            load_consolidation_chunks(&conn, &ws1, &proj1a, &s2)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            load_consolidation_chunks(&conn, &ws1, &proj1b, &s3)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            load_consolidation_chunks(&conn, &ws2, &proj2, &s4)
                .unwrap()
                .len(),
            1
        );

        // 3. Workspace delete removes s3's chunk progress, leaving ws2 intact.
        delete_workspace(&mut conn, &ws1, true, Compaction::Skip, PurgeMode::Commit).unwrap();
        assert!(
            load_consolidation_chunks(&conn, &ws1, &proj1b, &s3)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            load_consolidation_chunks(&conn, &ws2, &proj2, &s4)
                .unwrap()
                .len(),
            1
        );
    }

    /// The `fingerprint=stage` pairs a resume in this scope would load.
    fn chunk_stages(
        conn: &Connection,
        ws: WorkspaceId,
        proj: ProjectId,
        session: SessionId,
    ) -> Vec<String> {
        load_consolidation_chunks(conn, &ws, &proj, &session)
            .unwrap()
            .into_iter()
            .map(|c| format!("{}={}", c.chunk_fingerprint, c.extraction_json))
            .collect()
    }

    /// A moved session's map-reduce checkpoints follow it, so a resumed
    /// consolidation in the target scope finds its completed stages and the
    /// publish there prunes them. A stage the target already holds for the
    /// same fingerprint (left by a move before the fix) wins over the
    /// incoming duplicate, and another session's stages stay where they are.
    #[test]
    fn move_session_carries_its_consolidation_chunk_progress() {
        let (_tmp, mut conn, src_ws, src_proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let dst_proj = get_or_create_project(&mut conn, &dst_ws, "target", None).unwrap();
        let sid = seed_movable_session(&mut conn, src_ws, src_proj);
        let sibling = SessionId::new();
        begin_session(&mut conn, &hook_session(sibling, src_ws, src_proj, None)).unwrap();
        for (ws, project, session, fp, stage) in [
            (src_ws, src_proj, sid, "fp-a", "stage a"),
            (src_ws, src_proj, sid, "fp-b", "stage b"),
            (dst_ws, dst_proj, sid, "fp-b", "kept b"),
            (src_ws, src_proj, sibling, "fp-a", "sibling"),
        ] {
            record_consolidation_chunk(&conn, &ws, &project, &session, fp, stage).unwrap();
        }

        move_session(
            &mut conn,
            sid,
            dst_ws,
            dst_proj,
            PagesMode::Move,
            None,
            true,
        )
        .unwrap();

        assert_eq!(
            chunk_stages(&conn, dst_ws, dst_proj, sid),
            ["fp-a=stage a", "fp-b=kept b"]
        );
        assert!(chunk_stages(&conn, src_ws, src_proj, sid).is_empty());
        assert_eq!(
            chunk_stages(&conn, src_ws, src_proj, sibling),
            ["fp-a=sibling"]
        );
    }

    /// Moving a project to another workspace takes its sessions' map-reduce
    /// checkpoints along, including a row that a move before the fix left in
    /// a third workspace. A stage the destination already holds for the same
    /// session and fingerprint wins, and another project's stages stay put.
    #[test]
    fn move_project_workspace_carries_consolidation_chunk_progress() {
        let (_tmp, mut conn, src_ws, proj) = fresh_db();
        let dst_ws = get_or_create_workspace(&mut conn, "other").unwrap();
        let third_ws = get_or_create_workspace(&mut conn, "third").unwrap();
        let other_proj = get_or_create_project(&mut conn, &src_ws, "other", None).unwrap();
        let sid = SessionId::new();
        begin_session(&mut conn, &hook_session(sid, src_ws, proj, None)).unwrap();
        end_session(&mut conn, &sid, None).unwrap();
        let other = SessionId::new();
        begin_session(&mut conn, &hook_session(other, src_ws, other_proj, None)).unwrap();
        for (ws, project, session, fp, stage) in [
            (src_ws, proj, sid, "fp-a", "stage a"),
            (src_ws, proj, sid, "fp-b", "stage b"),
            (dst_ws, proj, sid, "fp-b", "kept b"),
            (third_ws, proj, sid, "fp-c", "stage c"),
            (src_ws, other_proj, other, "fp-a", "other"),
        ] {
            record_consolidation_chunk(&conn, &ws, &project, &session, fp, stage).unwrap();
        }

        move_project_workspace(&mut conn, &proj, &src_ws, &dst_ws).unwrap();

        assert_eq!(
            chunk_stages(&conn, dst_ws, proj, sid),
            ["fp-a=stage a", "fp-b=kept b", "fp-c=stage c"]
        );
        assert!(chunk_stages(&conn, src_ws, proj, sid).is_empty());
        assert!(chunk_stages(&conn, third_ws, proj, sid).is_empty());
        assert_eq!(
            chunk_stages(&conn, src_ws, other_proj, other),
            ["fp-a=other"]
        );
    }

    /// Merging a project moves its sessions' map-reduce checkpoints into the
    /// target instead of letting the source's delete cascade them away. A
    /// stage the target already holds for the same session and fingerprint
    /// wins, and the stages of the target's own sessions and of another
    /// project stay put.
    #[test]
    fn merge_project_carries_consolidation_chunk_progress() {
        let (_tmp, mut conn, ws, source) = fresh_db();
        let target = get_or_create_project(&mut conn, &ws, "target", None).unwrap();
        let other_proj = get_or_create_project(&mut conn, &ws, "other", None).unwrap();
        let sid = SessionId::new();
        begin_session(&mut conn, &hook_session(sid, ws, source, None)).unwrap();
        end_session(&mut conn, &sid, None).unwrap();
        let resident = SessionId::new();
        begin_session(&mut conn, &hook_session(resident, ws, target, None)).unwrap();
        let other = SessionId::new();
        begin_session(&mut conn, &hook_session(other, ws, other_proj, None)).unwrap();
        for (project, session, fp, stage) in [
            (source, sid, "fp-a", "stage a"),
            (source, sid, "fp-b", "stage b"),
            (target, sid, "fp-b", "kept b"),
            (target, resident, "fp-a", "resident"),
            (other_proj, other, "fp-a", "other"),
        ] {
            record_consolidation_chunk(&conn, &ws, &project, &session, fp, stage).unwrap();
        }

        merge_project(&mut conn, ws, source, target, &[], true).unwrap();

        assert_eq!(
            chunk_stages(&conn, ws, target, sid),
            ["fp-a=stage a", "fp-b=kept b"]
        );
        assert_eq!(chunk_stages(&conn, ws, target, resident), ["fp-a=resident"]);
        assert_eq!(chunk_stages(&conn, ws, other_proj, other), ["fp-a=other"]);
    }
}
