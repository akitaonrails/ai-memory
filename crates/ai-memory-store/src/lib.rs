//! SQLite storage layer for ai-memory.
//!
//! The crate owns a single SQLite file under `<data_dir>/db/memory.sqlite`,
//! opens it in WAL mode with foreign keys on, runs all pending migrations
//! at startup, and exposes a [`WriterHandle`] that serialises every mutation
//! through a dedicated OS thread.
//!
//! Reader-side APIs land in milestone M1-B; the writer + migrations are
//! sufficient for M1-A's "drop a page in, see it persisted" demo.

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, TransactionBehavior};

mod api_credentials;
mod auto_improve;
pub mod belief;
mod dashboard;
pub mod decay;
mod error;
mod fts_query;
mod grants;
mod maintenance;
mod migrations;
pub mod oauth;
mod ops;
pub mod password;
mod profile;
mod provenance;
mod retrieval_criteria;
mod retrieval_history;
pub use provenance::{
    CompiledSource, CompiledSourceObservation, MAX_COMPILED_SOURCES_PAGE, PageCompiledSources,
    PageDisagreement, PageProvenance, PageSource,
};
mod project_authz;
mod project_coordinates;
pub mod query_signals;
mod reader;
mod redact;
mod redact_coverage;
mod redact_names;
pub use redact_coverage::REDACT_EXCLUDED_COLUMNS;
pub use redact_names::RedactNameMatch;
mod relink;
mod retrieval_tuning;
mod scope;
mod session_consolidation;
mod session_transcript;
pub mod users;
pub mod web_sessions;
mod workstream;
mod writer;

pub use fts_query::{FtsStopwords, prepare_fts5_query};
pub use redact::{
    REDACT_BATCH_ROWS, RedactBatch, RedactBatchOutcome, RedactHit, RedactPlan, RedactTable,
    redact_covered_columns, redact_stored_apply, redact_stored_apply_batch, redact_stored_batch,
    redact_stored_scan, rescrub_text,
};
pub use relink::{LinkExtractor, LinkRepairBatch, LinkRepairCursor};

pub use api_credentials::{AuthenticatedApiUser, generate_api_key, preview_for as api_key_preview};
pub use auto_improve::{
    ABANDONED_SWEEP_CLAIM_ERROR, AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS, ApproveAutoImproveProposal,
    ApproveAutoImproveProposalResult, AutoImproveProposalDetail, AutoImproveProposalEvent,
    AutoImproveProposalOperation, AutoImproveProposalStatus, AutoImproveProposalSummary,
    AutoImproveRejectionSummary, AutoImproveTelemetryAggregate, AutoImproveTelemetryCount,
    FailAutoImproveProposal, INTERRUPTED_REVIEW_CLAIM_ERROR, InterruptedAutoImproveClaim,
    NewAutoImproveProposal, OwnedAutoImproveProposalDetail, PendingAutoImproveReview,
    PendingAutoImproveScope, RejectAutoImproveProposal, SkippedProposal, StageAutoImproveRun,
    StagedAutoImproveRun, StagedAutoImproveRunReport, artifact_path_for,
};
pub use belief::{BeliefInputs, CONFIDENCE_CAP, confidence};
pub use dashboard::{AgentUsage, RegisteredAgent};
pub use decay::{
    DecayParams, SALIENCE_MAX, SALIENCE_MIN, SALIENCE_STEP, TierLambdas,
    lambda_from_half_life_days, retention_score, retention_score_with_breadth,
    salience_after_feedback,
};
pub use error::{
    AmbiguousMatch, AmbiguousProjectHolder, AmbiguousProjectHolders, StoreError, StoreResult,
};
pub use grants::{
    GrantFilter, GrantListing, GrantOutcome, ProjectGrant, WorkspaceGrantFilter,
    WorkspaceGrantListing,
};
pub use maintenance::MaintenanceJob;
pub use migrations::{SchemaStatus, schema_status};
pub use oauth::{
    CodeBinding, ExchangeOutcome, NewAuthorizationCode, NewTokenPair, OAuthAccessUser, OAuthSignIn,
    RefreshOutcome, SignInProof, generate_oauth_secret, pkce_s256_matches,
};
pub use ops::{
    AdmittedSession, AdoptedProjectIdentity, BootstrapChunkRecord, CompactSummary, Compaction,
    ConditionalBatchUpsert, ConditionalUpsert, ConsolidationChunkRecord, DateOnlyTtlPage,
    DeleteWorkspaceSummary, EmbedOutcome, EmbeddingWrite, EntityBackfillSummary,
    HookSessionAdmission, IdentityResolution, IdleEndAction, IdleEndCandidate, IdleEndResult,
    IngestObservationOutcome, LifecycleOnlyEndOutcome, MAX_PENDING_INBOX_MESSAGES,
    MergeProjectPage, MergeProjectSummary, MessagePurgeProject, MessagePurgeScope,
    MessagePurgeSummary, MoveSessionSummary, MoveSummary, ObservationPruneOutcome, OkfMigratedPage,
    PAGE_WINDOW_BACKFILL_BATCH, PagePrecondition, PageWindowBackfillSummary, PagesMode,
    ProjectAliasWriteResolution, PurgeMode, PurgeSessionSummary, PurgeSummary, ReorgSummary,
    RepairSessionTimesSummary, RepairedSessionTimes, SessionTimesCandidate, SessionTimesSkipReason,
    SkippedSessionTimes, StaleAfterRepair, backfill_entity_index, backfill_page_windows,
    backfill_page_windows_in_batches, purge_session, record_embed_failure,
};
pub use profile::{
    NewProfileCandidate, PROFILE_CANDIDATES_LIMIT, PROFILE_DIGEST_READ_CAP, PROFILE_HARVEST_BATCH,
    ProfileCandidateRow, ProfileDigestInputs, ProfileHarvestMark, ProfileHarvestProject,
    ProfileLedgerEntry, ProfileOptOut, ProfilePageRow, ProfilePromptRow, ProfileScopePage,
    ProjectProfileFlags,
};
pub use project_authz::{
    AccessMode, GLOBAL_SCOPE_WRITE_FORBIDDEN, GrantLevel, ProjectAccess, ProjectAuthz,
    ProjectPrincipal, RESTRICTED_PROJECT_FORBIDDEN, ScopeCaller, authorize_project,
    resolve_project_authz,
};
pub use query_signals::{
    QUERY_SIGNAL_COUNT_CAP, QUERY_SIGNAL_TEXT_MAX_CHARS, QuerySignalRow, normalize_query,
    query_hash, query_signal_boost,
};
pub use reader::{
    ActivityWindow, AgentSessionCount, AnswerEvidenceMeta, AuditEvent, AuditLogFilter,
    AutoImproveCandidateSession, AutoImproveParkedClaim, BriefPageBody, BriefingPage,
    BriefingSnapshot, ClientActivity, ContaminationFinding, ContaminationReport,
    ContaminationSummary, ContradictionEdge, CrossProjectEdge, DecayCandidate, DecayTombstone,
    DerivedIndexStatus, EmbeddingTripleCount, FTS_HIGHLIGHT_END, FTS_HIGHLIGHT_START,
    FeedbackFinding, FileSessionRef, GraphVia, HandoffListPage, HealthDetail, HealthPage,
    HybridSearch, HybridSearchOutcome, IdleOpenSession, InboxCount, InboxEntry,
    InterruptedSessionCandidate, LinkGraph, LinkGraphEdge, LinkGraphNode, LintSummary,
    MANAGED_RUN_LEASE_CANDIDATES_MAX, ManagedRunLeaseState, ObservationHit, ObservationOrder,
    ObservationPage, ObservationPageResult, ObservationProjectionTotals, ObservationRecord,
    OpenSession, PAGE_KINDS, PAGE_VERSIONS_MAX_LIMIT, PROJECT_LINK_GRAPH_MAX_NODES, PageAuthor,
    PageFilter, PageHit, PageHitWithMeta, PageLinks, PageLinksPreview, PageMeta, PageSummary,
    PageVersion, PageVersionBody, PageVersions, PageWithSourceFiles,
    ProjectCoordinateCollisionReason, ProjectCoordinateDiagnostic, ProjectCoordinateStatus,
    ProjectSummary, RELATED_WALK_MAX_DEPTH, RELATED_WALK_MAX_NODES, ReaderPool,
    ReindexTargetStatus, RelatedNode, RelatedPage, RrfContributions, SESSION_LINE_TITLE_CHARS,
    SUBSTANTIVE_OBSERVATION_KIND_SQL, ScopeRow, SearchExplain, SessionActivity,
    SessionConsolidationQueue, SessionConsolidationSummary, SessionDependentRows,
    SessionEndDisposition, SessionKindSummary, SessionLine, SessionObservationSnapshot,
    SessionPromptTitles, SessionSummary, SessionSummaryBackfillCandidate, SessionToolTitles,
    SessionUsageView, SettledPage, SimilarPageHint, StatusCounts, StorageStatus, StoredEmbedding,
    StoredPageBody, StreamTimings, TokenCallOrder, TokenCallQuery, TokenCallView, TokenUsageReport,
    UngroundedPage, VectorQuery, WikiFileFingerprintRow, WorkspaceScopeRow, WorkspaceSummary,
    f32_vec_to_bytes, highlighted_snippet_html, plain_snippet, project_name_fold_key,
};
pub use retrieval_criteria::{
    MAX_QUERY_SCOPES, MAX_RESULT_LIMIT, ParsedExtraScopes, RetrievalCriteria, parse_extra_scopes,
};
pub use retrieval_history::{
    DEFAULT_RETRIEVAL_HISTORY_RETENTION, NewRetrievalHistory, NewRetrievalHistoryHit,
    RETRIEVAL_HISTORY_QUERY_MAX_CHARS, RetrievalHistoryHitRow, RetrievalHistoryPage,
    RetrievalHistoryRow,
};
pub use retrieval_tuning::{DEFAULT_TOOL_RESULT_WEIGHT, RetrievalTuning, is_session_recall_query};
pub use scope::{
    PRIVATE_PROFILE_NEEDS_USER, ResolvedScope, ResolvedWriteScope, ScopeName, ScopeResolutionError,
    ScopeResolver, ScopeSource, WORKSPACE_PROJECT_PAIR_REQUIRED, authorize_scope_for,
    authorize_scope_for_caller, create_explicit_scope, create_explicit_scope_guarded,
    create_explicit_scope_guarded_for_caller, create_global_scope, create_profile_scope,
    create_profile_scope_for_caller, lookup_existing_scope, lookup_existing_scope_guarded,
    lookup_existing_scope_guarded_for_caller, lookup_existing_workspace, lookup_global_scope,
    lookup_profile_scope, lookup_project_id_guarded, lookup_project_id_guarded_for_caller,
    resolve_extra_read_scopes_for_caller, resolve_many_existing_scopes,
    resolve_many_existing_scopes_guarded, resolve_many_existing_scopes_guarded_for_caller,
};
pub use session_consolidation::{
    SESSION_CONSOLIDATION_MAX_ATTEMPTS, SessionConsolidationJob, TRANSPORT_RECOVERY_MAX_ATTEMPTS,
    TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR, enqueue_in_tx,
};
pub use users::{LoginUser, TOKEN_HASH_LEN, TOKEN_RAW_LEN, TokenPepper, hash_token};
pub use web_sessions::{LiveWebSession, WebSession, hash_session_secret};
pub use workstream::{
    FinishWorkstreamRun, FinishedWorkstreamRun, LegacyWorkstreamFingerprints,
    LinkManagedRunSessionInScope, LinkOrAdoptManagedRunSession, ManagedLaunchScope,
    ManagedRunAuthority, ManagedRunContext, ManagedRunHookIdentity, ManagedRunSessionLink,
    ManagedSessionBoundary, NativeSessionHolder, OperationalWorkstreamSummary, PollAttachedSession,
    PrepareWorkstreamRun, PreparedWorkstreamRun, RenameWorkstream, RenamedWorkstream,
    RenewedAttachLease, StoredManagedRunStatus, StoredWorkstreamSummary,
    WorkstreamOperationalStatus, WorkstreamSelection, WorkstreamSelector,
};
pub use writer::{HookIngestOptions, LinkRepairSummary, StartupContextAcceptance, WriterHandle};

/// Filename used inside the data dir's `db/` subdirectory.
pub const DB_FILENAME: &str = "memory.sqlite";

/// Maximum Unicode scalar count accepted for a persisted MCP client label.
pub const CLIENT_ACTIVITY_MAX_NAME_CHARS: usize = 64;
/// Maximum distinct named MCP clients persisted for one UTC day. Calls from
/// additional labels are folded into [`CLIENT_ACTIVITY_OVERFLOW_CLIENT`].
pub const CLIENT_ACTIVITY_MAX_CLIENTS_PER_DAY: usize = 128;
/// Stable label used when a UTC day's client-cardinality budget is exhausted.
pub const CLIENT_ACTIVITY_OVERFLOW_CLIENT: &str = "other";

/// Default soft cap for the read-only connection pool.
const READER_POOL_SOFT_CAP: usize = 4;

/// Size the `-wal` file is truncated back to after a checkpoint (`PRAGMA
/// journal_size_limit`). SQLite's default keeps the file at its high-water
/// mark forever, so one large transaction (a `VACUUM`, a backfill, a bulk
/// import) leaves a `-wal` as big as the database, and a crash then replays it
/// in full on the next start. This does not cap a running transaction: the WAL
/// still grows as far as that transaction needs.
const WAL_JOURNAL_SIZE_LIMIT_BYTES: i64 = 64 * 1024 * 1024;

/// Open (and migrate) a [`Store`] rooted at the given data directory.
pub struct Store {
    /// Cloneable handle to submit mutations.
    pub writer: WriterHandle,
    /// Cloneable handle for read-only queries.
    pub reader: ReaderPool,
    db_path: PathBuf,
}

/// Per-connection SQLite page cache budget: 64 MiB (negative = KiB).
const SQLITE_CACHE_SIZE_KIB: i64 = -65_536;
/// Per-connection memory-mapped I/O window: 1 GiB on 64-bit, 256 MiB on 32-bit.
#[cfg(target_pointer_width = "64")]
const SQLITE_MMAP_SIZE_BYTES: i64 = 1_073_741_824;
#[cfg(not(target_pointer_width = "64"))]
const SQLITE_MMAP_SIZE_BYTES: i64 = 268_435_456;

/// Apply performance and concurrency PRAGMAs shared by writer and reader connections.
pub(crate) fn apply_connection_pragmas(conn: &Connection) -> StoreResult<()> {
    conn.pragma_update(None, "busy_timeout", 5_000)?; // ms
    conn.pragma_update(None, "cache_size", SQLITE_CACHE_SIZE_KIB)?;
    conn.pragma_update(None, "mmap_size", SQLITE_MMAP_SIZE_BYTES)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(())
}

impl Store {
    /// Open an existing backup snapshot, applying any outstanding migrations.
    /// Unlike [`Self::open`], this refuses to initialize an absent or blank
    /// database: a restore must validate what the archive supplied before it
    /// replaces the live data. Applied history is required even when the
    /// snapshot contains no pages; refinery still validates that history.
    ///
    /// # Errors
    /// Returns [`StoreError::UninitializedSnapshot`] when the snapshot is
    /// absent, empty, or has no applied migration history. Other I/O, SQLite
    /// and migration errors propagate as for [`Self::open`].
    pub fn open_snapshot(data_dir: &Path) -> StoreResult<Self> {
        let db_path = data_dir.join("db").join(DB_FILENAME);
        match std::fs::metadata(&db_path) {
            Ok(metadata) if metadata.is_file() && metadata.len() > 0 => {}
            Ok(_) => return Err(StoreError::UninitializedSnapshot),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::UninitializedSnapshot);
            }
            Err(error) => return Err(error.into()),
        }
        // Open read-write WITHOUT SQLITE_OPEN_CREATE: a pre-migration package
        // can carry an uncheckpointed `-wal` sidecar without `-shm`, and
        // SQLite's `SQLITE_OPEN_READ_ONLY` refuses to recover a WAL without
        // `-shm`. Opening read-write without CREATE lets SQLite recover the
        // WAL and rebuild `-shm` while still never creating an absent file or
        // manufacturing migration history.
        let conn =
            Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let has_history: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master \
             WHERE type = 'table' AND name = 'refinery_schema_history')",
            [],
            |row| row.get(0),
        )?;
        if !has_history
            || !conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM refinery_schema_history)",
                [],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(StoreError::UninitializedSnapshot);
        }
        drop(conn);
        Self::open(data_dir)
    }

    /// Open the SQLite file at `<data_dir>/db/memory.sqlite`, applying any
    /// outstanding migrations, then spawn the writer thread and prepare
    /// the read-only connection pool.
    ///
    /// # Errors
    /// Returns [`StoreError`] if the file cannot be opened, migrations
    /// cannot be applied, or the writer thread fails to start.
    pub fn open(data_dir: &Path) -> StoreResult<Self> {
        let db_dir = data_dir.join("db");
        create_private_dir_all(&db_dir)?;
        let db_path = db_dir.join(DB_FILENAME);
        create_private_file_if_missing(&db_path)?;

        let mut conn = Connection::open(&db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "journal_size_limit", WAL_JOURNAL_SIZE_LIMIT_BYTES)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        apply_connection_pragmas(&conn)?;
        // Writer transactions start IMMEDIATE: a deferred transaction that
        // has already read cannot wait through the busy handler when it
        // upgrades to write, so another process holding the write lock (an
        // external `wal_checkpoint(TRUNCATE)`, a sqlite3 shell) failed hook
        // admission at once with "database is locked". IMMEDIATE takes the
        // lock at BEGIN, where `busy_timeout` applies. Refinery's
        // per-migration transactions below inherit it unchanged otherwise.
        conn.set_transaction_behavior(TransactionBehavior::Immediate);

        // SQLite cannot disable FK enforcement inside refinery's per-migration
        // transaction. Keep it off while migrations rebuild tables, then enable
        // it for all runtime reads/writes below.
        conn.pragma_update(None, "foreign_keys", "OFF")?;
        migrations::run(&mut conn)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // A fresh connection has no query history. Include tables that grew
        // since their last analysis when SQLite checks which statistics to refresh.
        ops::optimize_planner_stats(&conn)?;

        // One-shot, idempotent entity-index backfill (docs/temporal.md).
        // Populates entities/entity_page_links from existing frontmatter
        // for pages that predate entity extraction, so the entity
        // retrieval stream and `as_of` timelines work on an upgraded
        // store without a manual reindex. A store already populated
        // through the write path finds no candidate pages and returns
        // immediately. Runs single-threaded here, before the writer actor
        // spawns, so it completes before the server accepts traffic.
        let entity_backfill = ops::backfill_entity_index(&mut conn)?;
        if entity_backfill.links_added > 0 {
            tracing::info!(
                pages = entity_backfill.pages_backfilled,
                links = entity_backfill.links_added,
                "entity index backfilled from existing frontmatter"
            );
        }

        // Chunked, resumable, WAL-bounded backfill of page ingestion windows
        // (reshaped V62, #776). V62 now adds `valid_from`/`valid_to` and their
        // index as cheap DDL; this reconstructs the same windows the original
        // in-migration backfill produced, but in bounded batches with a WAL
        // checkpoint between each instead of one multi-hour transaction. Runs
        // single-threaded here, before the writer actor spawns, so it completes
        // before the server accepts traffic. A store already backfilled (every
        // page has a non-NULL `valid_from`) is a fast no-op.
        ops::backfill_page_windows(&mut conn)?;
        let coordinate_keys = project_coordinates::backfill(&mut conn)?;
        if coordinate_keys > 0 {
            tracing::info!(
                projects = coordinate_keys,
                "project coordinate keys backfilled"
            );
        }
        for twin in project_coordinates::shadowing_empty_twins(&conn, 20)? {
            tracing::warn!(
                workspace = %twin.workspace,
                project = %twin.name,
                owner = %twin.owner,
                "empty project '{}' holds the canonical name of '{}'; it is skipped when \
                 resolving that name, and can be renamed out of the way with \
                 `ai-memory rename-project --workspace {} --project-id {} --to {}-empty`",
                twin.name,
                twin.owner,
                twin.workspace,
                twin.id,
                twin.name
            );
        }
        let cjk_backfill = ops::backfill_cjk_indexes(&mut conn)?;
        if cjk_backfill.pages > 0 || cjk_backfill.observations > 0 {
            tracing::info!(
                pages = cjk_backfill.pages,
                observations = cjk_backfill.observations,
                "CJK search indexes backfilled"
            );
        }

        // After the startup backfills, so only the writer's own commands
        // are logged for bare-link re-resolution (#2954).
        relink::install_presence_log(&conn)?;
        let writer = WriterHandle::spawn(conn);
        let reader = ReaderPool::new(&db_path, READER_POOL_SOFT_CAP)?;
        Ok(Self {
            writer,
            reader,
            db_path,
        })
    }

    /// Path of the SQLite file on disk.
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Release the database for process exit: close the read pool (idle
    /// connections dropped, later reads refused with
    /// [`StoreError::ReaderClosed`], a read still running dropping its
    /// connection on return), then have the writer run a final
    /// `wal_checkpoint(TRUNCATE)`, close its connection and stop.
    ///
    /// The server exits without joining the writer thread (detached tasks keep
    /// clones of [`WriterHandle`] alive), so without this a stop leaves the
    /// whole `-wal` behind for the next start to replay. Best effort: a
    /// checkpoint held back by a reader is logged, not returned, and commands
    /// sent afterwards fail with [`StoreError::WriterClosed`]. Wrap the call in
    /// a timeout; it waits behind whatever the writer is running.
    pub async fn close(&self) {
        self.reader.close();
        self.writer.checkpoint_and_close().await;
    }
}

/// Create missing database-directory components with owner-only access while
/// leaving an existing installation's permissions untouched.
fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(path)
}

/// Reserve a new SQLite file with restrictive permissions before SQLite writes
/// its first page. Existing databases retain their current permissions.
fn create_private_file_if_missing(path: &Path) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    match options.open(path) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    /// Seal a handoff or message as the writer requires, with the built-in rules.
    fn sanitized<T: ai_memory_core::Scrub>(value: T) -> ai_memory_core::Sanitized<T> {
        ai_memory_core::Sanitized::new(value, &ai_memory_core::Sanitizer::builtin())
    }

    use super::*;
    use ai_memory_core::{
        ActorContext, AgentKind, HandoffAcceptance, HandoffId, HandoffState, LinkTarget,
        ManagedRunId, NewHandoff, NewObservation, NewPage, NewSession, NewWorkstreamEvent,
        ObservationId, ObservationKind, OwnerFilter, PageEvidence, PageEvidenceKind, PageId,
        PagePath, ProjectId, Sanitized, Sanitizer, SessionId, Tier, UserId, WorkspaceId,
        WorkstreamEventKind, WorkstreamId,
    };
    use rusqlite::{Connection, params};
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;

    #[cfg(unix)]
    #[test]
    fn open_creates_private_database_directory_and_file() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("data");
        let store = Store::open(&root).unwrap();

        assert_eq!(
            std::fs::metadata(root.join("db"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(store.db_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[tokio::test]
    async fn reopening_refreshes_observation_statistics_after_growth() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "planner-stats").await;
        aged_open_session(&store, ws, proj, 1, 1).await;
        store.close().await;

        let estimate_sql = "SELECT CAST(stat AS INTEGER) FROM sqlite_stat1 \
                            WHERE idx = 'idx_observations_project'";
        let conn = Connection::open(store.db_path()).unwrap();
        conn.execute_batch(
            "ANALYZE observations;
             WITH RECURSIVE copies(n) AS (
                 VALUES (1) UNION ALL SELECT n + 1 FROM copies WHERE n < 256
             )
             INSERT INTO observations (id, session_id, workspace_id, project_id, kind, title, body, created_at)
             SELECT randomblob(16), session_id, workspace_id, project_id, kind, title, body, created_at
             FROM observations CROSS JOIN copies;",
        )
        .unwrap();
        let stale: i64 = conn.query_row(estimate_sql, [], |r| r.get(0)).unwrap();
        assert_eq!(stale, 1);
        drop(conn);

        let reopened = Store::open(tmp.path()).unwrap();
        let estimate: i64 = reopened
            .reader
            .with_conn(|conn| Ok(conn.query_row(estimate_sql, [], |r| r.get(0))?))
            .await
            .unwrap();
        assert!(
            estimate > stale,
            "observation count still estimated at {estimate}"
        );
    }

    #[tokio::test]
    async fn live_store_refreshes_planner_statistics_across_open_reader_pool() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "live-planner-stats").await;
        aged_open_session(&store, ws, proj, 1, 1).await;

        let estimate_sql = "SELECT CAST(stat AS INTEGER) FROM sqlite_stat1 \
                            WHERE idx = 'idx_observations_project'";
        let plan_sql = "EXPLAIN QUERY PLAN \
                        SELECT COUNT(*) FROM observations_fts \
                        CROSS JOIN observations ON observations.rowid = observations_fts.rowid \
                        WHERE observations_fts MATCH 'obs'";

        // Snapshot statistics at 1 observation while `store` stays live.
        {
            let conn = Connection::open(store.db_path()).unwrap();
            conn.execute_batch("ANALYZE observations;").unwrap();
        }

        // Use a 1-slot reader pool alongside `store.reader` so we deterministically
        // hit the exact same pooled read-only connection before and after growth.
        let single_reader = ReaderPool::new(store.db_path(), 1).unwrap();
        let explain = |conn: &Connection| -> StoreResult<Vec<String>> {
            let mut stmt = conn.prepare(plan_sql)?;
            let details = stmt
                .query_map([], |row| row.get::<_, String>(3))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(details)
        };

        let (stale_est, stale_plan) = store
            .reader
            .with_conn(move |conn| {
                let est: i64 = conn.query_row(estimate_sql, [], |r| r.get(0))?;
                Ok((est, explain(conn)?))
            })
            .await
            .unwrap();
        assert_eq!(stale_est, 1);
        assert!(
            stale_plan
                .iter()
                .any(|detail| detail.contains("SCAN observations")),
            "expected stale 1-row stats to plan an observations scan, got {stale_plan:?}"
        );

        let initial_single_plan = single_reader.with_conn(explain).await.unwrap();
        assert!(
            initial_single_plan
                .iter()
                .any(|detail| detail.contains("SCAN observations")),
            "expected pooled reader to cache stale 1-row stats, got {initial_single_plan:?}"
        );

        // Grow `observations` 512x while `store` and `single_reader` remain open.
        {
            let conn = Connection::open(store.db_path()).unwrap();
            conn.execute_batch(
                "WITH RECURSIVE copies(n) AS (
                     VALUES (1) UNION ALL SELECT n + 1 FROM copies WHERE n < 512
                 )
                 INSERT INTO observations (id, session_id, workspace_id, project_id, kind, title, body, created_at)
                 SELECT randomblob(16), session_id, workspace_id, project_id, kind, title, body, created_at
                 FROM observations CROSS JOIN copies;",
            )
            .unwrap();
        }

        // Refreshing `sqlite_stat1` on the writer alone leaves an already-open
        // pooled read-only connection planning with its cached stale statistics.
        store.writer.optimize_planner_stats().await.unwrap();
        let before_pool_refresh = single_reader.with_conn(explain).await.unwrap();
        assert!(
            before_pool_refresh
                .iter()
                .any(|detail| detail.contains("SCAN observations")),
            "open read-only connection should retain cached stale stats until recycled: {before_pool_refresh:?}"
        );

        // Bumping the reader pool generation recycles pooled connections so both
        // pools immediately plan with the refreshed `sqlite_stat1` without restart.
        single_reader.refresh_planner_stats();
        store.reader.refresh_planner_stats();

        let after_single_plan = single_reader.with_conn(explain).await.unwrap();
        assert!(
            after_single_plan
                .iter()
                .any(|detail| detail.contains("SEARCH observations USING INTEGER PRIMARY KEY")),
            "recycled pooled reader must switch to rowid lookup, got {after_single_plan:?}"
        );

        let (fresh_est, fresh_plan) = store
            .reader
            .with_conn(move |conn| {
                let est: i64 = conn.query_row(estimate_sql, [], |r| r.get(0))?;
                Ok((est, explain(conn)?))
            })
            .await
            .unwrap();
        assert!(
            fresh_est > stale_est,
            "observation count still estimated at {fresh_est}"
        );
        assert!(
            fresh_plan
                .iter()
                .any(|detail| detail.contains("SEARCH observations USING INTEGER PRIMARY KEY")),
            "store.reader must switch to rowid lookup without restart, got {fresh_plan:?}"
        );
    }

    /// A read bounded by one session must not depend on planner statistics to
    /// stay bounded: they can be missing, and the sampled ones estimate a huge
    /// project below a session. A statement that names the index cannot be
    /// prepared without it, which checks the statements the methods really run.
    #[tokio::test]
    async fn session_scoped_observation_reads_name_the_session_index() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "session-index").await;
        let session = aged_open_session(&store, ws, proj, 1, 2).await;
        Connection::open(store.db_path())
            .unwrap()
            .execute_batch("DROP INDEX idx_observations_session;")
            .unwrap();

        let mut results = store
            .reader
            .read_session_observations(ws, proj, session, |snapshot| {
                Ok(vec![
                    ("kind_summary", snapshot.kind_summary().err()),
                    ("projection_totals", snapshot.projection_totals().err()),
                    ("tool_titles", snapshot.tool_titles().err()),
                    ("least_trusted_class", snapshot.least_trusted_class().err()),
                ])
            })
            .await
            .unwrap();
        results.push((
            "read_session_observations_in_scope",
            store
                .reader
                .read_session_observations_in_scope(ws, proj, session, |_| Ok(()))
                .await
                .err(),
        ));
        results.push((
            "observations_for_session_in_scope",
            store
                .reader
                .observations_for_session_in_scope(ws, proj, session)
                .await
                .err(),
        ));
        results.push((
            "observations_for_file",
            store
                .reader
                .observations_for_file(ws, proj, OwnerFilter::Any, "src/lib.rs".into(), 5)
                .await
                .err(),
        ));
        for mode in [PurgeMode::Preview, PurgeMode::Commit] {
            results.push((
                "purge_session",
                store
                    .writer
                    .purge_session(ws, proj, session, None, Compaction::Skip, mode)
                    .await
                    .err(),
            ));
        }

        for (read, error) in results {
            let error = error.map(|error| error.to_string()).unwrap_or_default();
            assert!(
                error.contains("no such index: idx_observations_session"),
                "{read} left the index to the planner: {error:?}"
            );
        }
    }

    #[test]
    fn open_snapshot_migrates_a_snapshot_from_the_first_schema() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("db")).unwrap();
        let path = tmp.path().join("db").join(DB_FILENAME);
        let mut conn = Connection::open(&path).unwrap();
        migrations::run_to(&mut conn, 1).unwrap();
        drop(conn);

        let store = Store::open_snapshot(tmp.path()).unwrap();
        drop(store);
        let conn = Connection::open(&path).unwrap();
        let applied: i64 = conn
            .query_row("SELECT COUNT(*) FROM refinery_schema_history", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(applied > 1, "the historical snapshot must still migrate");
    }

    #[tokio::test]
    async fn open_snapshot_recovers_uncheckpointed_wal_without_shm() {
        let src = TempDir::new().unwrap();
        let src_store = Store::open(src.path()).unwrap();
        let ws = src_store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = src_store
            .writer
            .get_or_create_project(ws, "wal-test", None)
            .await
            .unwrap();
        drop(src_store);

        // Open a direct WAL connection with autocheckpoint disabled so a new
        // committed row lives exclusively in `-wal`, never in the main DB file.
        let src_db = src.path().join("db").join(DB_FILENAME);
        let writer = Connection::open(&src_db).unwrap();
        writer.pragma_update(None, "journal_mode", "WAL").unwrap();
        writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        writer
            .execute(
                "INSERT INTO workspaces (id, name, created_at) VALUES (?1, 'wal-only-ws', '2026-01-01T00:00:00Z')",
                params![WorkspaceId::new().as_bytes()],
            )
            .unwrap();

        let src_wal = src.path().join("db").join("memory.sqlite-wal");
        assert!(
            std::fs::metadata(&src_wal).unwrap().len() > 0,
            "WAL file must contain the uncheckpointed transaction"
        );

        // Copy only the main DB and `-wal` (deliberately omitting `-shm`),
        // matching what `restore --pre-migration-package` extracts.
        let snap = TempDir::new().unwrap();
        std::fs::create_dir(snap.path().join("db")).unwrap();
        std::fs::copy(&src_db, snap.path().join("db").join(DB_FILENAME)).unwrap();
        std::fs::copy(&src_wal, snap.path().join("db").join("memory.sqlite-wal")).unwrap();
        drop(writer);

        assert!(!snap.path().join("db").join("memory.sqlite-shm").exists());

        let restored = Store::open_snapshot(snap.path())
            .expect("open_snapshot must recover uncheckpointed -wal without -shm");
        assert!(
            restored
                .reader
                .list_projects_with_stats(None)
                .await
                .unwrap()
                .iter()
                .any(|p| p.project_id == proj.to_string()),
            "pre-existing rows must also survive"
        );
        drop(restored);

        let verify_conn = Connection::open(snap.path().join("db").join(DB_FILENAME)).unwrap();
        let wal_only_exists: bool = verify_conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM workspaces WHERE name = 'wal-only-ws')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(wal_only_exists, "WAL-only row must survive open_snapshot");
    }

    fn sample_page(ws: WorkspaceId, proj: ProjectId, path: &str, body: &str) -> NewPage {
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

    fn proposal(
        path: &str,
        op: AutoImproveProposalOperation,
        body: &str,
    ) -> NewAutoImproveProposal {
        NewAutoImproveProposal {
            operation: op,
            target_path: PagePath::new(path).unwrap(),
            kind: "note".into(),
            title: "Proposed".into(),
            confidence: 0.9,
            rationale: "rationale".into(),
            evidence_json: serde_json::json!([{"source":"test"}]),
            body_markdown: body.into(),
            artifact_sha256: None,
            edit_mode: None,
            patch_json: None,
            expected_base_body_sha256: None,
        }
    }

    fn delete_scheduler_state(store: &Store, ws: WorkspaceId, proj: ProjectId) {
        let conn = Connection::open(store.db_path()).unwrap();
        conn.execute(
            "DELETE FROM auto_improve_scheduler_state WHERE workspace_id = ?1 AND project_id = ?2",
            params![ws.as_bytes(), proj.as_bytes()],
        )
        .unwrap();
    }

    fn stage_input(
        ws: WorkspaceId,
        proj: ProjectId,
        proposals: Vec<NewAutoImproveProposal>,
    ) -> StageAutoImproveRun {
        StageAutoImproveRun {
            sanitizer: Sanitizer::builtin(),
            workspace_id: ws,
            project_id: proj,
            session_id: None,
            provider: Some("test".into()),
            model: Some("model".into()),
            summary: Some("summary".into()),
            warnings_json: serde_json::json!([]),
            rejected_candidates_json: serde_json::json!([]),
            config_json: serde_json::json!({"mode":"stage"}),
            proposal_actor: ActorContext {
                agent: Some("auto_improve".into()),
                ..ActorContext::default()
            },
            proposals,
        }
    }

    fn sha256(body: &str) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(body.as_bytes());
        hasher.finalize().into()
    }

    fn latest_snapshot(
        db_path: &std::path::Path,
        ws: WorkspaceId,
        proj: ProjectId,
        path: &str,
    ) -> (PageId, [u8; 32], i64) {
        let conn = Connection::open(db_path).unwrap();
        let (id, hash, updated): (Vec<u8>, Vec<u8>, i64) = conn.query_row(
            "SELECT id, body_sha256, updated_at FROM pages WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND is_latest = 1",
            params![ws.as_bytes(), proj.as_bytes(), path],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        (
            PageId::from_slice(&id).unwrap(),
            hash.try_into().unwrap(),
            updated,
        )
    }

    #[tokio::test]
    async fn maintenance_scheduler_state_round_trips_per_job() {
        let tmp = TempDir::new().unwrap();
        {
            let store = Store::open(tmp.path()).unwrap();
            assert_eq!(
                store
                    .reader
                    .maintenance_job_last_success(MaintenanceJob::ForgetSweep)
                    .await
                    .unwrap(),
                None
            );

            store
                .writer
                .record_maintenance_job_success(MaintenanceJob::ForgetSweep)
                .await
                .unwrap();
        }
        let store = Store::open(tmp.path()).unwrap();
        assert!(
            store
                .reader
                .maintenance_job_last_success(MaintenanceJob::ForgetSweep)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            store
                .reader
                .maintenance_job_last_success(MaintenanceJob::RuleLint)
                .await
                .unwrap(),
            None
        );
    }

    fn telemetry_count(rows: &[AutoImproveTelemetryCount], key: &str) -> usize {
        rows.iter()
            .find(|row| row.key == key)
            .map(|row| row.count)
            .unwrap_or(0)
    }

    // Issue #157: the documented safety invariant "pinned pages are never
    // rewritten by auto-improvement" is enforced at the single apply point
    // every flow shares (manual approval AND require_approval=false
    // auto-apply), so no prompt phrasing or approval policy can bypass it.
    #[tokio::test]
    async fn approve_refuses_update_proposals_against_pinned_pages() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();

        // A pinned decision record and an unpinned sibling.
        let mut pinned = sample_page(ws, proj, "decisions/adr-0001.md", "immutable decision");
        pinned.pinned = true;
        store.writer.upsert_page(pinned).await.unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/mutable.md", "old body"))
            .await
            .unwrap();

        let staged = store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                proj,
                vec![
                    proposal(
                        "decisions/adr-0001.md",
                        AutoImproveProposalOperation::Update,
                        "rewritten decision",
                    ),
                    proposal(
                        "notes/mutable.md",
                        AutoImproveProposalOperation::Update,
                        "new body",
                    ),
                ],
            ))
            .await
            .unwrap();
        let actor = ActorContext::default();

        // Pinned target: refused as a conflict, nothing written.
        let approve = |proposal_id, path: &str, body: &str| ApproveAutoImproveProposal {
            workspace_id: ws,
            project_id: proj,
            proposal_id,
            page: sample_page(ws, proj, path, body),
            actor: actor.clone(),
            author_id: None,
            checkpoint: None,
        };
        assert_eq!(
            store
                .writer
                .approve_auto_improve_proposal(approve(
                    staged.proposal_ids[0],
                    "decisions/adr-0001.md",
                    "rewritten decision",
                ))
                .await
                .unwrap(),
            ApproveAutoImproveProposalResult::Conflict,
            "pinned target must be refused"
        );
        let detail = store
            .reader
            .auto_improve_proposal_detail(ws, proj, staged.proposal_ids[0])
            .await
            .unwrap()
            .unwrap();
        assert!(
            detail
                .decision_reason
                .as_deref()
                .is_some_and(|r| r.contains("pinned")),
            "decision reason must say WHY: {:?}",
            detail.decision_reason
        );
        let (_, body_hash, _) = latest_snapshot(store.db_path(), ws, proj, "decisions/adr-0001.md");
        assert_eq!(
            body_hash,
            sha256("immutable decision"),
            "pinned body untouched"
        );

        // Unpinned sibling still approves normally.
        assert!(matches!(
            store
                .writer
                .approve_auto_improve_proposal(approve(
                    staged.proposal_ids[1],
                    "notes/mutable.md",
                    "new body",
                ))
                .await
                .unwrap(),
            ApproveAutoImproveProposalResult::Approved { .. }
        ));
    }

    #[tokio::test]
    async fn auto_improve_migration_and_stage_persist_reopen_list_detail_scope() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        let other = store
            .writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();
        let staged = store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                proj,
                vec![proposal(
                    "notes/a.md",
                    AutoImproveProposalOperation::Create,
                    "# A",
                )],
            ))
            .await
            .unwrap();
        assert_eq!(staged.proposal_ids.len(), 1);
        let pending = store
            .reader
            .list_auto_improve_proposals(ws, proj, Some(AutoImproveProposalStatus::Pending), 10)
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].target_path.as_str(), "notes/a.md");
        let detail = store
            .reader
            .auto_improve_proposal_detail(ws, proj, staged.proposal_ids[0])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.events.len(), 1);
        assert_eq!(detail.edit_mode, "full_page");
        assert!(detail.patch_json.is_none());
        assert!(detail.expected_base_body_sha256.is_none());
        assert_eq!(
            detail.artifact_path,
            format!("_pending/auto-improve/{}.md", staged.proposal_ids[0])
        );
        assert!(
            store
                .reader
                .auto_improve_proposal_detail(ws, other, staged.proposal_ids[0])
                .await
                .unwrap()
                .is_none()
        );
        drop(store);
        let reopened = Store::open(tmp.path()).unwrap();
        assert_eq!(
            reopened
                .reader
                .list_auto_improve_proposals(ws, proj, None, 10)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn auto_improve_reject_pending_only_records_event() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        let id = store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                proj,
                vec![proposal(
                    "notes/r.md",
                    AutoImproveProposalOperation::Create,
                    "# R",
                )],
            ))
            .await
            .unwrap()
            .proposal_ids[0];
        let actor = ActorContext {
            user: Some("reviewer".into()),
            ..ActorContext::default()
        };
        store
            .writer
            .reject_auto_improve_proposal(RejectAutoImproveProposal {
                workspace_id: ws,
                project_id: proj,
                proposal_id: id,
                reason: "nope".into(),
                actor: actor.clone(),
                author_id: None,
            })
            .await
            .unwrap();
        let detail = store
            .reader
            .auto_improve_proposal_detail(ws, proj, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.summary.status, AutoImproveProposalStatus::Rejected);
        assert_eq!(detail.decision_reason.as_deref(), Some("nope"));
        assert_eq!(detail.events.last().unwrap().event, "rejected");
        let rejections = store
            .reader
            .recent_auto_improve_rejections(ws, proj, 10, None)
            .await
            .unwrap();
        assert_eq!(rejections.len(), 1);
        assert_eq!(rejections[0].target_path.as_deref(), Some("notes/r.md"));
        assert_eq!(rejections[0].reason, "nope");
        assert_eq!(rejections[0].source_proposal_id, Some(id));
        assert_eq!(rejections[0].normalized_fingerprint.len(), 64);
        assert!(
            store
                .writer
                .reject_auto_improve_proposal(RejectAutoImproveProposal {
                    workspace_id: ws,
                    project_id: proj,
                    proposal_id: id,
                    reason: "again".into(),
                    actor,
                    author_id: None
                })
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn auto_improve_old_pending_proposal_survives_rejection_buffer_migration() {
        let tmp = TempDir::new().unwrap();
        let db_dir = tmp.path().join("db");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_path = db_dir.join(DB_FILENAME);
        let mut conn = Connection::open(&db_path).unwrap();
        migrations::run_to(&mut conn, 23).unwrap();
        let ws = ops::get_or_create_workspace(&mut conn, "default").unwrap();
        let proj = ops::get_or_create_project(&mut conn, &ws, "app", None).unwrap();
        // Era-appropriate raw insert: this fixture stops at V23 on purpose,
        // while `stage_run` writes whatever columns the CURRENT schema has, and
        // every later migration that adds one would break a test about an older
        // era.
        let id = ai_memory_core::AutoImproveProposalId::new();
        let run_id = ai_memory_core::AutoImproveRunId::new();
        let now = jiff::Timestamp::now().as_microsecond();
        conn.execute(
            "INSERT INTO auto_improve_runs \
             (id, workspace_id, project_id, warnings_json, rejected_candidates_json, \
              config_json, proposal_actor_json, created_at) \
             VALUES (?1, ?2, ?3, '[]', '[]', '{}', '{}', ?4)",
            params![run_id.as_bytes(), ws.as_bytes(), proj.as_bytes(), now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO auto_improve_proposals \
             (id, run_id, workspace_id, project_id, status, operation, target_path, kind, \
              title, confidence, rationale, evidence_json, body_markdown, body_sha256, \
              artifact_path, staged_at) \
             VALUES (?1, ?2, ?3, ?4, 'pending', 'create', 'notes/old.md', 'note', 'old', \
                     0.9, 'r', '[]', 'body', ?5, ?6, ?7)",
            params![
                id.as_bytes(),
                run_id.as_bytes(),
                ws.as_bytes(),
                proj.as_bytes(),
                &sha256("body")[..],
                auto_improve::artifact_path_for(id),
                now,
            ],
        )
        .unwrap();
        drop(conn);

        let store = Store::open(tmp.path()).unwrap();
        store
            .writer
            .reject_auto_improve_proposal(RejectAutoImproveProposal {
                workspace_id: ws,
                project_id: proj,
                proposal_id: id,
                reason: "old pending still rejectable".into(),
                actor: ActorContext::default(),
                author_id: None,
            })
            .await
            .unwrap();

        let detail = store
            .reader
            .auto_improve_proposal_detail(ws, proj, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.summary.status, AutoImproveProposalStatus::Rejected);
        assert_eq!(detail.edit_mode, "full_page");
        assert_eq!(
            store
                .reader
                .recent_auto_improve_rejections(ws, proj, 10, None)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn auto_improve_stage_derives_snapshots_and_validates_sessions() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        let other = store
            .writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();

        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/update.md", "old"))
            .await
            .unwrap();
        let (latest_id, latest_hash, latest_updated) =
            latest_snapshot(store.db_path(), ws, proj, "notes/update.md");
        let staged = store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                proj,
                vec![
                    proposal(
                        "notes/create.md",
                        AutoImproveProposalOperation::Create,
                        "new",
                    ),
                    proposal(
                        "notes/update.md",
                        AutoImproveProposalOperation::Update,
                        "newer",
                    ),
                ],
            ))
            .await
            .unwrap();
        let create = store
            .reader
            .auto_improve_proposal_detail(ws, proj, staged.proposal_ids[0])
            .await
            .unwrap()
            .unwrap();
        assert!(create.target_latest_page_id_at_stage.is_none());
        assert!(create.target_body_sha256_at_stage.is_none());
        assert!(create.target_updated_at_at_stage.is_none());
        let update = store
            .reader
            .auto_improve_proposal_detail(ws, proj, staged.proposal_ids[1])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(update.target_latest_page_id_at_stage, Some(latest_id));
        assert_eq!(update.target_body_sha256_at_stage, Some(latest_hash));
        assert_eq!(update.target_updated_at_at_stage, Some(latest_updated));

        // A Create whose target already exists is a create/update
        // misclassification (ordinary LLM error), not corrupt state: it is
        // skipped, not fatal, so the run still records. See
        // `a_create_on_an_existing_page_is_skipped_not_fatal`.
        let misclassified = store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                proj,
                vec![proposal(
                    "notes/update.md",
                    AutoImproveProposalOperation::Create,
                    "bad",
                )],
            ))
            .await
            .unwrap();
        assert!(
            misclassified.proposal_ids.is_empty(),
            "the misclassified create is skipped, not staged"
        );

        let out_of_scope_session = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: out_of_scope_session,
                workspace_id: ws,
                project_id: other,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        let mut input = stage_input(
            ws,
            proj,
            vec![proposal(
                "notes/session.md",
                AutoImproveProposalOperation::Create,
                "session",
            )],
        );
        input.session_id = Some(out_of_scope_session);
        assert!(store.writer.stage_auto_improve_run(input).await.is_err());
    }

    #[tokio::test]
    async fn auto_improve_duplicate_pending_target_rolls_back_run() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        assert!(
            store
                .writer
                .stage_auto_improve_run(stage_input(
                    ws,
                    proj,
                    vec![
                        proposal("notes/dupe.md", AutoImproveProposalOperation::Create, "one"),
                        proposal("notes/dupe.md", AutoImproveProposalOperation::Create, "two"),
                    ],
                ))
                .await
                .is_err()
        );
        assert!(
            store
                .reader
                .list_auto_improve_proposals(ws, proj, None, 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn auto_improve_stage_persists_validator_rejections_with_scope_isolation() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        let other = store
            .writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();

        let mut input = stage_input(ws, proj, Vec::new());
        input.rejected_candidates_json = serde_json::json!([{
            "reason": "duplicate_existing_path",
            "evidence": "notes/repeat.md",
            "target_path": "notes/repeat.md",
            "kind": "note",
            "operation": "create_or_update",
            "edit_mode": "full_page"
        }]);
        let staged = store.writer.stage_auto_improve_run(input).await.unwrap();

        let rejections = store
            .reader
            .recent_auto_improve_rejections(ws, proj, 10, None)
            .await
            .unwrap();
        assert_eq!(rejections.len(), 1);
        assert_eq!(
            rejections[0].target_path.as_deref(),
            Some("notes/repeat.md")
        );
        assert_eq!(rejections[0].kind.as_deref(), Some("note"));
        assert_eq!(rejections[0].source_run_id, Some(staged.run_id));
        assert_eq!(rejections[0].source_proposal_id, None);
        assert!(
            store
                .reader
                .recent_auto_improve_rejections(ws, other, 10, None)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn auto_improve_fail_pending_only_records_event() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        let id = store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                proj,
                vec![proposal(
                    "notes/fail.md",
                    AutoImproveProposalOperation::Create,
                    "fail",
                )],
            ))
            .await
            .unwrap()
            .proposal_ids[0];
        let actor = ActorContext {
            agent: Some("admission".into()),
            ..ActorContext::default()
        };
        store
            .writer
            .fail_auto_improve_proposal(FailAutoImproveProposal {
                workspace_id: ws,
                project_id: proj,
                proposal_id: id,
                reason: "admission denied".into(),
                record_rejection: true,
                actor: actor.clone(),
                author_id: None,
            })
            .await
            .unwrap();
        let detail = store
            .reader
            .auto_improve_proposal_detail(ws, proj, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.summary.status, AutoImproveProposalStatus::Failed);
        assert_eq!(detail.events.last().unwrap().event, "failed");
        let rejections = store
            .reader
            .recent_auto_improve_rejections(ws, proj, 10, None)
            .await
            .unwrap();
        assert_eq!(rejections.len(), 1);
        assert_eq!(rejections[0].target_path.as_deref(), Some("notes/fail.md"));
        assert_eq!(rejections[0].reason, "admission denied");
        assert!(
            store
                .writer
                .fail_auto_improve_proposal(FailAutoImproveProposal {
                    workspace_id: ws,
                    project_id: proj,
                    proposal_id: id,
                    reason: "again".into(),
                    record_rejection: true,
                    actor,
                    author_id: None,
                })
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn auto_improve_fail_without_rejection_leaves_rejections_empty() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        let id = store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                proj,
                vec![proposal(
                    "notes/outage.md",
                    AutoImproveProposalOperation::Create,
                    "outage",
                )],
            ))
            .await
            .unwrap()
            .proposal_ids[0];
        store
            .writer
            .fail_auto_improve_proposal(FailAutoImproveProposal {
                workspace_id: ws,
                project_id: proj,
                proposal_id: id,
                reason: "admission webhook policy request failed".into(),
                record_rejection: false,
                actor: ActorContext::default(),
                author_id: None,
            })
            .await
            .unwrap();
        let detail = store
            .reader
            .auto_improve_proposal_detail(ws, proj, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.summary.status, AutoImproveProposalStatus::Failed);
        assert_eq!(detail.events.last().unwrap().event, "failed");
        let rejections = store
            .reader
            .recent_auto_improve_rejections(ws, proj, 10, None)
            .await
            .unwrap();
        assert!(rejections.is_empty(), "{rejections:?}");
    }

    #[tokio::test]
    async fn auto_improve_telemetry_aggregate_counts_learning_activity_only() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        let other = store
            .writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();

        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/update.md", "old update"))
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "procedures/patch.md", "old patch"))
            .await
            .unwrap();

        let mut update = proposal(
            "notes/update.md",
            AutoImproveProposalOperation::Update,
            "new update",
        );
        update.kind = "decision".into();
        let mut patch = proposal(
            "procedures/patch.md",
            AutoImproveProposalOperation::Update,
            "new patch",
        );
        patch.kind = "procedure".into();
        patch.edit_mode = Some("patch".into());
        patch.patch_json = Some(serde_json::json!([{ "op": "append", "content": "new" }]));
        patch.expected_base_body_sha256 = Some(sha256("old patch"));

        let staged = store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                proj,
                vec![
                    proposal(
                        "notes/pending.md",
                        AutoImproveProposalOperation::Create,
                        "pending",
                    ),
                    proposal(
                        "notes/approved.md",
                        AutoImproveProposalOperation::Create,
                        "approved",
                    ),
                    proposal(
                        "notes/rejected.md",
                        AutoImproveProposalOperation::Create,
                        "rejected",
                    ),
                    proposal(
                        "notes/failed.md",
                        AutoImproveProposalOperation::Create,
                        "failed",
                    ),
                    proposal(
                        "notes/conflict.md",
                        AutoImproveProposalOperation::Create,
                        "proposal",
                    ),
                    update,
                    patch,
                ],
            ))
            .await
            .unwrap();
        let approved_id = staged.proposal_ids[1];
        let rejected_id = staged.proposal_ids[2];
        let failed_id = staged.proposal_ids[3];
        let conflict_id = staged.proposal_ids[4];
        let actor = ActorContext::default();

        store
            .writer
            .approve_auto_improve_proposal(ApproveAutoImproveProposal {
                workspace_id: ws,
                project_id: proj,
                proposal_id: approved_id,
                page: sample_page(ws, proj, "notes/approved.md", "approved"),
                actor: actor.clone(),
                author_id: None,
                checkpoint: None,
            })
            .await
            .unwrap();
        store
            .writer
            .reject_auto_improve_proposal(RejectAutoImproveProposal {
                workspace_id: ws,
                project_id: proj,
                proposal_id: rejected_id,
                reason: "human rejected".into(),
                actor: actor.clone(),
                author_id: None,
            })
            .await
            .unwrap();
        store
            .writer
            .fail_auto_improve_proposal(FailAutoImproveProposal {
                workspace_id: ws,
                project_id: proj,
                proposal_id: failed_id,
                reason: "admission denied".into(),
                record_rejection: true,
                actor: actor.clone(),
                author_id: None,
            })
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/conflict.md", "external"))
            .await
            .unwrap();
        assert_eq!(
            store
                .writer
                .approve_auto_improve_proposal(ApproveAutoImproveProposal {
                    workspace_id: ws,
                    project_id: proj,
                    proposal_id: conflict_id,
                    page: sample_page(ws, proj, "notes/conflict.md", "proposal"),
                    actor: actor.clone(),
                    author_id: None,
                    checkpoint: None,
                })
                .await
                .unwrap(),
            ApproveAutoImproveProposalResult::Conflict
        );

        let mut curator_report = proposal(
            "reports/curator.md",
            AutoImproveProposalOperation::Create,
            "curator",
        );
        curator_report.kind = "curator_report".into();
        let mut telemetry_report = proposal(
            "reports/auto-improve.md",
            AutoImproveProposalOperation::Create,
            "telemetry",
        );
        telemetry_report.kind = "auto_improve_report".into();
        let maintenance_staged = store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                proj,
                vec![curator_report, telemetry_report],
            ))
            .await
            .unwrap();
        for id in maintenance_staged.proposal_ids {
            store
                .writer
                .reject_auto_improve_proposal(RejectAutoImproveProposal {
                    workspace_id: ws,
                    project_id: proj,
                    proposal_id: id,
                    reason: "maintenance rejected".into(),
                    actor: actor.clone(),
                    author_id: None,
                })
                .await
                .unwrap();
        }

        let mut eval_rejections = stage_input(ws, proj, Vec::new());
        eval_rejections.rejected_candidates_json = serde_json::json!([
            {
                "reason": "eval_gate_failed",
                "target_path": "eval/repeat.md",
                "kind": "note",
                "operation": "create",
                "edit_mode": "full_page",
                "summary": "same eval failure"
            },
            {
                "reason": "eval_gate_failed",
                "target_path": "eval/repeat.md",
                "kind": "note",
                "operation": "create",
                "edit_mode": "full_page",
                "summary": "same eval failure"
            },
            {
                "reason": "eval_gate_timeout",
                "target_path": "eval/timeout.md",
                "summary": "timeout"
            },
            {
                "reason": "eval_gate_error",
                "target_path": "eval/error.md",
                "summary": "error"
            }
        ]);
        store
            .writer
            .stage_auto_improve_run(eval_rejections)
            .await
            .unwrap();

        store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                other,
                vec![proposal(
                    "notes/other.md",
                    AutoImproveProposalOperation::Create,
                    "other",
                )],
            ))
            .await
            .unwrap();

        let aggregate = store
            .reader
            .auto_improve_telemetry_aggregate(ws, proj, 0, 10)
            .await
            .unwrap();
        assert_eq!(aggregate.run_count, 3);
        assert_eq!(aggregate.runs_with_learning_proposals, 1);
        assert_eq!(
            telemetry_count(&aggregate.proposals_by_status, "pending"),
            3
        );
        assert_eq!(
            telemetry_count(&aggregate.proposals_by_status, "approved"),
            1
        );
        assert_eq!(
            telemetry_count(&aggregate.proposals_by_status, "rejected"),
            1
        );
        assert_eq!(telemetry_count(&aggregate.proposals_by_status, "failed"), 1);
        assert_eq!(
            telemetry_count(&aggregate.proposals_by_status, "conflict"),
            1
        );
        assert_eq!(
            telemetry_count(&aggregate.proposals_by_operation, "create"),
            5
        );
        assert_eq!(
            telemetry_count(&aggregate.proposals_by_operation, "update"),
            2
        );
        assert_eq!(
            telemetry_count(&aggregate.proposals_by_edit_mode, "full_page"),
            6
        );
        assert_eq!(
            telemetry_count(&aggregate.proposals_by_edit_mode, "patch"),
            1
        );
        assert_eq!(telemetry_count(&aggregate.proposals_by_kind, "note"), 5);
        assert_eq!(telemetry_count(&aggregate.proposals_by_kind, "decision"), 1);
        assert_eq!(
            telemetry_count(&aggregate.proposals_by_kind, "procedure"),
            1
        );
        assert_eq!(
            telemetry_count(&aggregate.maintenance_proposals_by_kind, "curator_report"),
            1
        );
        assert_eq!(
            telemetry_count(
                &aggregate.maintenance_proposals_by_kind,
                "auto_improve_report"
            ),
            1
        );
        assert_eq!(
            telemetry_count(&aggregate.rejections_by_reason, "human rejected"),
            1
        );
        assert_eq!(
            telemetry_count(&aggregate.rejections_by_reason, "admission denied"),
            1
        );
        assert_eq!(
            telemetry_count(
                &aggregate.rejections_by_reason,
                "target changed since proposal was staged"
            ),
            1
        );
        assert_eq!(
            telemetry_count(&aggregate.rejections_by_reason, "eval_gate_failed"),
            2
        );
        assert_eq!(
            telemetry_count(&aggregate.rejections_by_reason, "eval_gate_timeout"),
            1
        );
        assert_eq!(
            telemetry_count(&aggregate.rejections_by_reason, "eval_gate_error"),
            1
        );
        assert_eq!(
            telemetry_count(&aggregate.rejections_by_reason, "maintenance rejected"),
            0,
            "maintenance/report proposal rejections must not pollute learning telemetry"
        );
        assert_eq!(
            telemetry_count(&aggregate.rejected_targets, "eval/repeat.md"),
            2
        );
        assert_eq!(
            telemetry_count(&aggregate.rejected_targets, "reports/curator.md"),
            0
        );
        assert!(
            aggregate
                .repeated_rejection_fingerprints
                .iter()
                .any(|row| row.count == 2)
        );
        assert_eq!(aggregate.eval_gate_rejections, 4);

        let top_one = store
            .reader
            .auto_improve_telemetry_aggregate(ws, proj, 0, 1)
            .await
            .unwrap();
        // The seven learning proposals tie, so the first path wins alphabetically.
        assert_eq!(aggregate.top_targets.len(), 7);
        assert_eq!(top_one.top_targets.len(), 1);
        assert_eq!(top_one.top_targets[0].key, "notes/approved.md");
        assert_eq!(
            top_one.proposals_by_status.len(),
            aggregate.proposals_by_status.len()
        );

        let top_zero = store
            .reader
            .auto_improve_telemetry_aggregate(ws, proj, 0, 0)
            .await
            .unwrap();
        assert!(top_zero.top_targets.is_empty());
        assert_eq!(
            top_zero.proposals_by_kind.len(),
            aggregate.proposals_by_kind.len()
        );

        assert_eq!(top_one.rejections_by_reason.len(), 1);
        assert_eq!(
            top_one.eval_gate_rejections, 4,
            "the eval-gate count must not depend on the top-N reason table"
        );

        let other_aggregate = store
            .reader
            .auto_improve_telemetry_aggregate(ws, other, 0, 10)
            .await
            .unwrap();
        assert_eq!(other_aggregate.run_count, 1);
        assert_eq!(
            telemetry_count(&other_aggregate.proposals_by_status, "pending"),
            1
        );
    }

    #[tokio::test]
    async fn auto_improve_approve_upserts_page_and_conflicts_are_sql_atomic() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        let actor = ActorContext {
            user: Some("approver".into()),
            ..ActorContext::default()
        };

        let create_id = store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                proj,
                vec![proposal(
                    "notes/new.md",
                    AutoImproveProposalOperation::Create,
                    "approved body",
                )],
            ))
            .await
            .unwrap()
            .proposal_ids[0];
        let result = store
            .writer
            .approve_auto_improve_proposal(ApproveAutoImproveProposal {
                workspace_id: ws,
                project_id: proj,
                proposal_id: create_id,
                page: sample_page(ws, proj, "notes/new.md", "approved body"),
                actor: actor.clone(),
                author_id: None,
                checkpoint: Some("ck".into()),
            })
            .await
            .unwrap();
        assert!(matches!(
            result,
            ApproveAutoImproveProposalResult::Approved { .. }
        ));
        let detail = store
            .reader
            .auto_improve_proposal_detail(ws, proj, create_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.summary.status, AutoImproveProposalStatus::Approved);
        assert!(detail.applied_page_id.is_some());
        assert_eq!(
            store
                .reader
                .page_body_by_ids(ws, proj, "notes/new.md")
                .await
                .unwrap()
                .unwrap()
                .body,
            "approved body"
        );

        let stale_create = store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                proj,
                vec![proposal(
                    "notes/existing.md",
                    AutoImproveProposalOperation::Create,
                    "proposal",
                )],
            ))
            .await
            .unwrap()
            .proposal_ids[0];
        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/existing.md", "external"))
            .await
            .unwrap();
        let conflict = store
            .writer
            .approve_auto_improve_proposal(ApproveAutoImproveProposal {
                workspace_id: ws,
                project_id: proj,
                proposal_id: stale_create,
                page: sample_page(ws, proj, "notes/existing.md", "proposal"),
                actor: actor.clone(),
                author_id: None,
                checkpoint: None,
            })
            .await
            .unwrap();
        assert_eq!(conflict, ApproveAutoImproveProposalResult::Conflict);
        let rejections = store
            .reader
            .recent_auto_improve_rejections(ws, proj, 10, None)
            .await
            .unwrap();
        assert!(rejections.iter().any(|rejection| {
            rejection.target_path.as_deref() == Some("notes/existing.md")
                && rejection.reason == "target changed since proposal was staged"
                && rejection.source_proposal_id == Some(stale_create)
        }));
        assert_eq!(
            store
                .reader
                .page_body_by_ids(ws, proj, "notes/existing.md")
                .await
                .unwrap()
                .unwrap()
                .body,
            "external"
        );

        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/update.md", "old"))
            .await
            .unwrap();
        let update = proposal(
            "notes/update.md",
            AutoImproveProposalOperation::Update,
            "new",
        );
        let update_id = store
            .writer
            .stage_auto_improve_run(stage_input(ws, proj, vec![update]))
            .await
            .unwrap()
            .proposal_ids[0];
        store
            .writer
            .upsert_page(sample_page(
                ws,
                proj,
                "notes/update.md",
                "changed elsewhere",
            ))
            .await
            .unwrap();
        let conflict = store
            .writer
            .approve_auto_improve_proposal(ApproveAutoImproveProposal {
                workspace_id: ws,
                project_id: proj,
                proposal_id: update_id,
                page: sample_page(ws, proj, "notes/update.md", "new"),
                actor,
                author_id: None,
                checkpoint: None,
            })
            .await
            .unwrap();
        assert_eq!(conflict, ApproveAutoImproveProposalResult::Conflict);
        assert_eq!(
            store
                .reader
                .page_body_by_ids(ws, proj, "notes/update.md")
                .await
                .unwrap()
                .unwrap()
                .body,
            "changed elsewhere"
        );
        assert_eq!(
            sha256("approved body"),
            latest_snapshot(store.db_path(), ws, proj, "notes/new.md").1
        );
    }

    #[tokio::test]
    async fn auto_improve_stage_rejects_patch_base_hash_mismatch() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "procedures/release.md", "old"))
            .await
            .unwrap();
        let mut patch = proposal(
            "procedures/release.md",
            AutoImproveProposalOperation::Update,
            "new",
        );
        patch.edit_mode = Some("patch".into());
        patch.patch_json =
            Some(serde_json::json!([{ "op": "append", "anchor": "## Steps", "content": "new" }]));
        patch.expected_base_body_sha256 = Some(sha256("different old body"));

        let err = store
            .writer
            .stage_auto_improve_run(stage_input(ws, proj, vec![patch]))
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("target changed since patch materialization")
        );
        assert!(
            store
                .reader
                .list_auto_improve_proposals(ws, proj, None, 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn auto_improve_stage_rejects_patch_missing_base_hash_and_create() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "procedures/release.md", "old"))
            .await
            .unwrap();

        let mut missing_hash = proposal(
            "procedures/release.md",
            AutoImproveProposalOperation::Update,
            "new",
        );
        missing_hash.edit_mode = Some("patch".into());
        missing_hash.patch_json = Some(serde_json::json!([{ "op": "append" }]));
        let err = store
            .writer
            .stage_auto_improve_run(stage_input(ws, proj, vec![missing_hash]))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("missing expected base body hash"));

        let mut create_patch = proposal(
            "procedures/new.md",
            AutoImproveProposalOperation::Create,
            "new",
        );
        create_patch.edit_mode = Some("patch".into());
        create_patch.patch_json = Some(serde_json::json!([{ "op": "append" }]));
        create_patch.expected_base_body_sha256 = Some(sha256("old"));
        let err = store
            .writer
            .stage_auto_improve_run(stage_input(ws, proj, vec![create_patch]))
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("patch proposal must use update operation")
        );
    }

    #[tokio::test]
    async fn auto_improve_approval_rejects_mismatched_page_author() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        let proposal_id = store
            .writer
            .stage_auto_improve_run(stage_input(
                ws,
                proj,
                vec![proposal(
                    "notes/author.md",
                    AutoImproveProposalOperation::Create,
                    "body",
                )],
            ))
            .await
            .unwrap()
            .proposal_ids[0];
        let mut page = sample_page(ws, proj, "notes/author.md", "body");
        page.author_id = Some(UserId::new());
        assert!(
            store
                .writer
                .approve_auto_improve_proposal(ApproveAutoImproveProposal {
                    workspace_id: ws,
                    project_id: proj,
                    proposal_id,
                    page,
                    actor: ActorContext::default(),
                    author_id: None,
                    checkpoint: None,
                })
                .await
                .is_err()
        );
        assert!(
            store
                .reader
                .page_body_by_ids(ws, proj, "notes/author.md")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn auto_improve_project_move_restamps_proposal_scope() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let src_ws = store
            .writer
            .get_or_create_workspace("source")
            .await
            .unwrap();
        let dst_ws = store.writer.get_or_create_workspace("dest").await.unwrap();
        let proj = store
            .writer
            .get_or_create_project(src_ws, "app", None)
            .await
            .unwrap();
        store
            .writer
            .ensure_auto_improve_scheduler_state(src_ws, proj)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        let claimed_session = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: claimed_session,
                workspace_id: src_ws,
                project_id: proj,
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
            .end_session(claimed_session, None)
            .await
            .unwrap();
        let candidate = store
            .reader
            .auto_improve_candidate_sessions(src_ws, proj, 0, 1)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert!(
            store
                .writer
                .claim_auto_improve_scheduler_session(
                    src_ws,
                    proj,
                    candidate.session_id,
                    candidate.ended_at,
                )
                .await
                .unwrap()
        );
        let proposal_id = store
            .writer
            .stage_auto_improve_run(stage_input(
                src_ws,
                proj,
                vec![proposal(
                    "notes/move.md",
                    AutoImproveProposalOperation::Create,
                    "move",
                )],
            ))
            .await
            .unwrap()
            .proposal_ids[0];
        let summary = store
            .writer
            .move_project_workspace(proj, src_ws, dst_ws)
            .await
            .unwrap();
        assert_eq!(summary.auto_improve_runs_moved, 1);
        assert_eq!(summary.auto_improve_proposals_moved, 1);
        assert_eq!(summary.auto_improve_scheduler_state_moved, 1);
        assert_eq!(summary.auto_improve_scheduler_claims_moved, 1);
        assert!(
            store
                .reader
                .auto_improve_proposal_detail(src_ws, proj, proposal_id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .reader
                .auto_improve_proposal_detail(dst_ws, proj, proposal_id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .reader
                .auto_improve_candidate_sessions(dst_ws, proj, 0, 10)
                .await
                .unwrap()
                .is_empty(),
            "moved scheduler claims should keep claimed sessions suppressed"
        );
    }

    /// `session_brief_pages` returns pinned / `_rules/` / `_slots/` pages
    /// WITH bodies (pinned first, then path order), recent titles for the
    /// whole project, and never leaks a sibling project's pages.
    #[tokio::test]
    async fn session_brief_pages_selects_core_pages_and_isolates_projects() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        let other = store
            .writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();

        let mut adr = sample_page(ws, proj, "decisions/adr-001.md", "single writer actor");
        adr.pinned = true;
        store.writer.upsert_page(adr).await.unwrap();
        store
            .writer
            .upsert_page(sample_page(
                ws,
                proj,
                "_rules/style.md",
                "no unwrap in runtime",
            ))
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "_slots/focus.md", "shipping v2 auth"))
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "concepts/queue.md", "ordinary page"))
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, other, "_rules/other.md", "sibling rule"))
            .await
            .unwrap();

        let (core, recent) = store
            .reader
            .session_brief_pages(ws, proj, 24, 10)
            .await
            .unwrap();

        let core_paths: Vec<&str> = core.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(
            core_paths,
            vec!["decisions/adr-001.md", "_rules/style.md", "_slots/focus.md"],
            "core = pinned first, then _rules/ + _slots/ by path; no ordinary pages"
        );
        assert!(core[0].pinned, "pinned flag must survive the round-trip");
        assert_eq!(
            core[1].body, "no unwrap in runtime",
            "core pages carry bodies"
        );

        let recent_paths: Vec<&str> = recent.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(
            recent.len(),
            4,
            "recent lists every latest page in the project"
        );
        assert!(
            recent_paths.contains(&"concepts/queue.md"),
            "ordinary pages appear as recent pointers"
        );
        assert!(
            !recent_paths.contains(&"_rules/other.md") && core.len() == 3,
            "sibling project pages must not leak into the brief"
        );
    }

    /// The brief's L0/L1 excerpts come from the frontmatter the core rows
    /// carry, A2-compacted pages included.
    #[tokio::test]
    async fn session_brief_pages_carry_frontmatter() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();

        let mut summarized = sample_page(ws, proj, "_rules/a-summarized.md", "full body");
        summarized.frontmatter_json =
            serde_json::json!({"abstract": "one-line pointer", "summary": "longer summary"});
        store.writer.upsert_page(summarized).await.unwrap();
        let mut compacted = sample_page(ws, proj, "_rules/b-compacted.md", "L1 line");
        compacted.frontmatter_json = serde_json::json!({"compacted": true});
        store.writer.upsert_page(compacted).await.unwrap();

        let (core, _) = store
            .reader
            .session_brief_pages(ws, proj, 24, 10)
            .await
            .unwrap();
        let by_path = |path: &str| core.iter().find(|p| p.path == path).unwrap();

        let summarized = by_path("_rules/a-summarized.md");
        assert_eq!(summarized.frontmatter_json["abstract"], "one-line pointer");
        assert_eq!(summarized.frontmatter_json["summary"], "longer summary");
        assert_eq!(
            by_path("_rules/b-compacted.md").frontmatter_json["compacted"],
            true
        );
    }

    #[tokio::test]
    async fn cross_project_links_surface_in_graph_briefing_and_lint() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let app = store
            .writer
            .get_or_create_project(ws, "app", None)
            .await
            .unwrap();
        let infra = store
            .writer
            .get_or_create_project(ws, "infra", None)
            .await
            .unwrap();

        // Target page in `infra`, then a page in `app` that depends on it
        // plus a dangling link to a non-existent project.
        store
            .writer
            .upsert_page(sample_page(ws, infra, "runbooks/02.md", "the runbook"))
            .await
            .unwrap();
        let mut dep = sample_page(ws, app, "concepts/dep.md", "needs infra + a typo");
        dep.links = vec![
            LinkTarget {
                workspace: None,
                project: Some("infra".into()),
                path: PagePath::new("runbooks/02.md").unwrap(),
                relation: None,
            },
            LinkTarget {
                workspace: None,
                project: Some("nope".into()),
                path: PagePath::new("ghost.md").unwrap(),
                relation: None,
            },
        ];
        store.writer.upsert_page(dep).await.unwrap();

        // Graph: exactly one resolved cross-project edge, app -> infra.
        let edges = store.reader.cross_project_edges(None, None).await.unwrap();
        assert_eq!(edges.len(), 1, "one resolved cross-project edge");
        assert_eq!(edges[0].from_project, "app");
        assert_eq!(edges[0].to_project, "infra");

        // Briefing degree: app depends on 1 project; infra has 1 dependent.
        let app_brief = store
            .reader
            .briefing_for_project(ws, app, 5, ai_memory_core::OwnerFilter::Any, false)
            .await
            .unwrap();
        assert_eq!(app_brief.cross_project_dependencies, 1);
        assert_eq!(app_brief.cross_project_dependents, 0);
        let infra_brief = store
            .reader
            .briefing_for_project(ws, infra, 5, ai_memory_core::OwnerFilter::Any, false)
            .await
            .unwrap();
        assert_eq!(infra_brief.cross_project_dependents, 1);

        // Lint: the dangling link to project `nope` is reported as unknown.
        let dangling = store
            .reader
            .dangling_cross_project_links(ws, app)
            .await
            .unwrap();
        assert_eq!(dangling.len(), 1, "only the unresolved `nope` link");
        assert_eq!(dangling[0].project, "nope");
        assert!(!dangling[0].project_exists);
    }

    #[tokio::test]
    async fn open_and_upsert_page() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        let id_a = store
            .writer
            .upsert_page(sample_page(ws, proj, "foo.md", "hello"))
            .await
            .unwrap();
        // Same body again: returns the same id, no supersession.
        let id_b = store
            .writer
            .upsert_page(sample_page(ws, proj, "foo.md", "hello"))
            .await
            .unwrap();
        assert_eq!(id_a, id_b);
        // Different body: supersession produces a new id.
        let id_c = store
            .writer
            .upsert_page(sample_page(ws, proj, "foo.md", "hello world"))
            .await
            .unwrap();
        assert_ne!(id_b, id_c);
    }

    #[tokio::test]
    async fn get_or_create_is_idempotent() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let a = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let b = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        assert_eq!(a, b);
        let pa = store
            .writer
            .get_or_create_project(a, "scratch", None)
            .await
            .unwrap();
        let pb = store
            .writer
            .get_or_create_project(a, "scratch", None)
            .await
            .unwrap();
        assert_eq!(pa, pb);
    }

    #[tokio::test]
    async fn session_agent_kind_migrations_preserve_observations() {
        let tmp = TempDir::new().unwrap();
        let db_dir = tmp.path().join("db");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_path = db_dir.join(DB_FILENAME);
        let mut conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        crate::migrations::run_to(&mut conn, 8).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();

        let ws = WorkspaceId::new();
        let proj = ProjectId::new();
        let sid = SessionId::new();
        let oid = ObservationId::new();
        conn.execute(
            "INSERT INTO workspaces (id, name, created_at) VALUES (?1, 'default', 1)",
            params![ws.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projects (id, workspace_id, name, created_at) \
             VALUES (?1, ?2, 'scratch', 1)",
            params![proj.as_bytes(), ws.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, workspace_id, project_id, agent_kind, started_at) \
             VALUES (?1, ?2, ?3, 'open-code', 1)",
            params![sid.as_bytes(), ws.as_bytes(), proj.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO observations (id, session_id, workspace_id, project_id, kind, title, body, created_at) \
             VALUES (?1, ?2, ?3, ?4, 'user_prompt', 'keep', 'this observation must survive', 1)",
            params![oid.as_bytes(), sid.as_bytes(), ws.as_bytes(), proj.as_bytes()],
        )
        .unwrap();
        drop(conn);

        let store = Store::open(tmp.path()).unwrap();
        let count = store.reader.status_counts().await.unwrap().observations;
        assert_eq!(count, 1, "V09 must not cascade-delete observations");

        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: SessionId::new(),
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::AntigravityCli,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
    }

    /// V78 rebuilds `sessions`, which `observations` and `ingest_keys`
    /// reference with ON DELETE CASCADE, and its own PRAGMA cannot switch
    /// enforcement off inside refinery's transaction. `Store::open` is the
    /// only production caller of the runner and must keep foreign keys off
    /// around it, or upgrading a V77 store deletes every observation.
    #[tokio::test]
    async fn opening_a_v77_store_keeps_observations_and_ingest_keys_through_v78() {
        let tmp = TempDir::new().unwrap();
        let db_dir = tmp.path().join("db");
        std::fs::create_dir_all(&db_dir).unwrap();
        let mut conn = Connection::open(db_dir.join(DB_FILENAME)).unwrap();
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        crate::migrations::run_to(&mut conn, 77).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        let ws = crate::ops::get_or_create_workspace(&mut conn, "default").unwrap();
        let proj = crate::ops::get_or_create_project(&mut conn, &ws, "scratch", None).unwrap();
        let sid = SessionId::new();
        conn.execute(
            "INSERT INTO sessions (id, workspace_id, project_id, agent_kind, started_at) \
             VALUES (?1, ?2, ?3, 'codex', 1)",
            params![sid.as_bytes(), ws.as_bytes(), proj.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO observations (id, session_id, workspace_id, project_id, kind, title, body, created_at) \
             VALUES (?1, ?2, ?3, ?4, 'user_prompt', 'keep', 'this observation must survive', 1)",
            params![
                ObservationId::new().as_bytes(),
                sid.as_bytes(),
                ws.as_bytes(),
                proj.as_bytes()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ingest_keys (project_id, key, seen_at, session_id, agent_kind) \
             VALUES (?1, 'k1', 1, ?2, 'codex')",
            params![proj.as_bytes(), sid.as_bytes()],
        )
        .unwrap();
        drop(conn);

        let store = Store::open(tmp.path()).unwrap();
        let count = store.reader.status_counts().await.unwrap().observations;
        assert_eq!(count, 1, "V78 must not cascade-delete observations");
        let conn = Connection::open(store.db_path()).unwrap();
        let keys: i64 = conn
            .query_row("SELECT COUNT(*) FROM ingest_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(keys, 1, "V78 must not cascade-delete ingest keys");
    }

    #[tokio::test]
    async fn serialises_parallel_writes() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        // Spawn 16 concurrent writes; the writer must serialise them.
        let mut handles = Vec::new();
        for i in 0..16 {
            let w = store.writer.clone();
            handles.push(tokio::spawn(async move {
                w.upsert_page(sample_page(
                    ws,
                    proj,
                    &format!("p{i}.md"),
                    &format!("body-{i}"),
                ))
                .await
            }));
        }
        for h in handles {
            h.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn recent_pages_returns_latest_only_in_order() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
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
        for i in 0..3u8 {
            store
                .writer
                .upsert_page(sample_page(
                    ws,
                    proj,
                    &format!("p{i}.md"),
                    &format!("body-{i}"),
                ))
                .await
                .unwrap();
        }
        // Bump the second page to force a later updated_at.
        store
            .writer
            .upsert_page(sample_page(ws, proj, "p1.md", "body-1-rev"))
            .await
            .unwrap();

        let hits = store.reader.recent_pages(10).await.unwrap();
        assert_eq!(hits.len(), 3, "is_latest filter should give us 3 pages");
        assert_eq!(
            hits[0].path.as_str(),
            "p1.md",
            "most-recently-updated first"
        );
    }

    #[tokio::test]
    async fn status_counts_zero_on_fresh_db() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let counts = store.reader.status_counts().await.unwrap();
        assert_eq!(counts.pages_latest, 0);
        assert_eq!(counts.pages_all, 0);
        assert_eq!(counts.sessions, 0);
        assert_eq!(counts.observations, 0);
    }

    #[tokio::test]
    async fn reindex_target_status_tracks_clean_and_dirty_store() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();

        let clean = store.reader.reindex_target_status().await.unwrap();
        assert!(clean.is_clean(), "fresh migrated DB must be reindex-clean");

        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "alpha.md", "body"))
            .await
            .unwrap();

        let dirty = store.reader.reindex_target_status().await.unwrap();
        assert!(
            !dirty.is_clean(),
            "existing rows must block lifecycle reindex"
        );
        assert!(dirty.nonzero_summary().contains("pages=1"));
    }

    #[tokio::test]
    async fn long_fts_queries_keep_late_matches_and_bound_highlighted_excerpts() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        let word = "é".repeat(400);
        let body = format!("{word} needle {word}");
        store
            .writer
            .upsert_page(sample_page(ws, proj, "late.md", &body))
            .await
            .unwrap();

        // Only the last query term occurs. Truncating MATCH would lose the hit.
        let absent = "aa bb cc dd ee ff gg hh ii jj kk ll";
        let search = |term: &str| {
            store
                .reader
                .search_pages(format!("{absent} {term}"), 5, None)
        };
        let short = store
            .reader
            .search_pages("needle".into(), 5, None)
            .await
            .unwrap();
        let hits = search("needle").await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, short[0].id);
        assert_eq!(hits[0].rank.to_bits(), short[0].rank.to_bits());
        let snippet = &hits[0].snippet;
        assert!(snippet.chars().count() <= 243);
        assert!(snippet.starts_with('…') && snippet.ends_with('…'));
        assert!(highlighted_snippet_html(snippet).contains("<mark>needle</mark>"));

        // A cut inside an oversized match must still close the highlight.
        let hits = search(&word).await.unwrap();
        let html = highlighted_snippet_html(&hits[0].snippet);
        assert!(html.starts_with("<mark>é") && html.ends_with("</mark>…"));

        // A title-only match gets the beginning of the body.
        let hits = search("test").await.unwrap();
        assert_eq!(hits[0].snippet, format!("{}…", "é".repeat(240)));

        // The same long query must honor the project scope before selecting excerpts.
        let other = store
            .writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, other, "other.md", "needle"))
            .await
            .unwrap();
        assert_eq!(search("needle").await.unwrap().len(), 2);
        let scoped = store
            .reader
            .search_pages_for_project(ws, proj, format!("{absent} needle"), 5, None)
            .await
            .unwrap();
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].id, short[0].id);
        assert_eq!(scoped[0].snippet, *snippet);
    }

    /// A long query's excerpt keeps snippet()'s 24-token budget instead of
    /// a character window about 1.7 times longer on prose (#3258).
    #[tokio::test]
    async fn long_fts_query_excerpts_keep_the_snippet_token_budget() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        let mut words: Vec<String> = (0..80).map(|i| format!("w{i:02}")).collect();
        words[40] = "needle".into();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "prose.md", &words.join(" ")))
            .await
            .unwrap();
        let tokens = |snippet: &str| {
            plain_snippet(snippet)
                .split(|c: char| !c.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .count()
        };
        let search = |query: &str| store.reader.search_pages(query.into(), 5, None);

        let short = search("needle").await.unwrap();
        let long = search("aa bb cc dd ee ff gg hh ii jj kk ll needle")
            .await
            .unwrap();
        assert_eq!(long[0].id, short[0].id);
        let html = highlighted_snippet_html(&long[0].snippet);
        assert!(html.contains("<mark>needle</mark>"), "{html}");
        // Six tokens of lead-in, as in a window that starts a quarter early.
        assert!(html.starts_with("…w34 w35"), "{html}");
        assert_eq!(tokens(&long[0].snippet), 24, "{html}");
        assert!(tokens(&short[0].snippet) <= 24);
        assert!(
            long[0].snippet.chars().count() <= short[0].snippet.chars().count() + 2,
            "long {html:?} vs short {:?}",
            short[0].snippet
        );

        // A title-only hit gets the first 24 tokens of the body.
        let title_only = search("aa bb cc dd ee ff gg hh ii jj kk ll test")
            .await
            .unwrap();
        assert_eq!(
            plain_snippet(&title_only[0].snippet),
            format!("{}…", words[..24].join(" "))
        );
    }

    /// The global `memory_query` path and the `as_of` path bound long-query
    /// excerpts like `search_pages` does (#3225).
    #[tokio::test]
    async fn long_fts_queries_bound_global_and_as_of_excerpts() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        let word = "é".repeat(400);
        store
            .writer
            .upsert_page(sample_page(
                ws,
                proj,
                "late.md",
                &format!("{word} needle {word}"),
            ))
            .await
            .unwrap();
        let query = "aa bb cc dd ee ff gg hh ii jj kk ll needle";
        let bounded = |snippet: &str| {
            let html = highlighted_snippet_html(snippet);
            assert!(html.contains("<mark>needle</mark>"), "{html}");
            assert!(snippet.chars().count() <= 24 * 10 + 3, "{html}");
        };

        let global = store
            .reader
            .search_pages_with_meta(query.into(), 5, None, None, Default::default())
            .await
            .unwrap();
        assert_eq!(global.len(), 1);
        bounded(&global[0].snippet);

        let as_of = jiff::Timestamp::now().as_microsecond();
        let historical = store
            .reader
            .search_pages_for_project_at(ws, proj, query.into(), 5, as_of, false)
            .await
            .unwrap();
        assert_eq!(historical.len(), 1);
        bounded(&historical[0].0.snippet);
    }

    #[tokio::test]
    async fn search_finds_inserted_page_and_counts_reflect_supersession() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();

        store
            .writer
            .upsert_page(sample_page(
                ws,
                proj,
                "alpha.md",
                "the quick brown fox jumps over the lazy dog",
            ))
            .await
            .unwrap();

        let hits = store
            .reader
            .search_pages("quick".into(), 10, None)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path.as_str(), "alpha.md");
        assert!(highlighted_snippet_html(&hits[0].snippet).contains("<mark>quick</mark>"));

        // Supersede: only the latest version should appear in counts'
        // pages_latest, and search should still return exactly one hit.
        store
            .writer
            .upsert_page(sample_page(
                ws,
                proj,
                "alpha.md",
                "a different sentence with quick still inside",
            ))
            .await
            .unwrap();

        let counts = store.reader.status_counts().await.unwrap();
        assert_eq!(counts.pages_latest, 1);
        assert_eq!(counts.pages_all, 2);

        let hits = store
            .reader
            .search_pages("quick".into(), 10, None)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(
            hits[0].snippet.contains("different"),
            "snippet should come from the latest version, got: {}",
            hits[0].snippet
        );
    }

    #[tokio::test]
    async fn search_ranks_page_authority_without_hiding_session_evidence() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();

        let mut decision = sample_page(
            ws,
            proj,
            "decisions/embedding-policy.md",
            "The current decision keeps LLM embeddings optional and uses them only for reranking.",
        );
        decision.title = "LLM embedding policy".into();
        decision.pinned = true;
        decision.frontmatter_json =
            serde_json::json!({"tags": ["decision", "canonical", "active"]});
        store.writer.upsert_page(decision).await.unwrap();

        let mut session = sample_page(
            ws,
            proj,
            "sessions/2026-07-27.md",
            "What is the current decision about LLM embeddings? This session preserves historical evidence and chronicleonlytoken.",
        );
        session.title = "What is the current decision about LLM embeddings?".into();
        session.tier = Tier::Episodic;
        store.writer.upsert_page(session).await.unwrap();

        for idx in 0..5 {
            let mut noisy_session = sample_page(
                ws,
                proj,
                &format!("sessions/noisy-{idx}.md"),
                "What is the current decision about LLM embeddings? This session repeats the question as historical evidence.",
            );
            noisy_session.title = "What is the current decision about LLM embeddings?".into();
            noisy_session.tier = Tier::Episodic;
            store.writer.upsert_page(noisy_session).await.unwrap();
        }

        let mut rejected = sample_page(
            ws,
            proj,
            "sessions/rejected-fixture.md",
            "What is the current decision about LLM embeddings? This obsolete answer repeats LLM embeddings current decision.",
        );
        rejected.title = "Current decision about LLM embeddings".into();
        rejected.tier = Tier::Episodic;
        rejected.frontmatter_json =
            serde_json::json!({"tags": ["superseded", "do_not_answer_from"]});
        store.writer.upsert_page(rejected).await.unwrap();

        let query = "what is the current decision about LLM embeddings";
        let scoped = store
            .reader
            .search_pages_for_project(ws, proj, query.into(), 10, None)
            .await
            .unwrap();
        let scoped_paths: Vec<&str> = scoped.iter().map(|hit| hit.path.as_str()).collect();
        assert_eq!(
            scoped_paths[0], "decisions/embedding-policy.md",
            "authority-ranked hits: {scoped:?}"
        );
        assert_eq!(
            scoped_paths.last().copied(),
            Some("sessions/rejected-fixture.md")
        );
        assert!(scoped.windows(2).all(|pair| pair[0].rank <= pair[1].rank));

        let top_one = store
            .reader
            .search_pages_for_project(ws, proj, query.into(), 1, None)
            .await
            .unwrap();
        assert_eq!(top_one[0].path.as_str(), "decisions/embedding-policy.md");

        let global = store
            .reader
            .search_pages_with_meta(query.into(), 10, None, None, crate::PageFilter::default())
            .await
            .unwrap();
        assert_eq!(global[0].path.as_str(), "decisions/embedding-policy.md");

        let hybrid = store
            .reader
            .hybrid_search(
                ws,
                proj,
                query.into(),
                None,
                String::new(),
                String::new(),
                0,
                1,
                None,
                false,
            )
            .await
            .unwrap();
        assert_eq!(hybrid[0].path.as_str(), "decisions/embedding-policy.md");

        let session_evidence = store
            .reader
            .search_pages_for_project(ws, proj, "chronicleonlytoken".into(), 10, None)
            .await
            .unwrap();
        assert_eq!(session_evidence.len(), 1);
        assert_eq!(session_evidence[0].path.as_str(), "sessions/2026-07-27.md");
    }

    /// Regression: bare `word:` in agent queries is FTS5 column syntax, not
    /// a literal token (`no such column: pick` / `memory`).
    #[tokio::test]
    async fn search_colon_tokens_do_not_error() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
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
        store
            .writer
            .upsert_page(sample_page(
                ws,
                proj,
                "handoff.md",
                "pick up handoff context from ai-memory bootstrap",
            ))
            .await
            .unwrap();

        let hits = store
            .reader
            .search_pages("pick: handoff bootstrap".into(), 10, None)
            .await
            .unwrap();
        assert!(
            !hits.is_empty(),
            "colon-sanitized query should match without SQLite column error"
        );
    }

    #[tokio::test]
    async fn search_is_accent_insensitive() {
        // V13: an accent-free query matches accented stored text (PT-friendly).
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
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
        store
            .writer
            .upsert_page(sample_page(
                ws,
                proj,
                "notes/decisao.md",
                "a descrição da sessão e a consolidação dos commits",
            ))
            .await
            .unwrap();

        let hits = store
            .reader
            .search_pages("descricao sessao".into(), 10, None)
            .await
            .unwrap();
        assert!(
            !hits.is_empty(),
            "accent-free query must match accented stored text"
        );
    }

    #[tokio::test]
    async fn search_boolean_or_still_works() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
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
        store
            .writer
            .upsert_page(sample_page(ws, proj, "quick.md", "quick answer"))
            .await
            .unwrap();

        let hits = store
            .reader
            .search_pages("quick OR slow".into(), 10, None)
            .await
            .unwrap();
        assert!(!hits.is_empty(), "OR must remain an FTS5 operator");
    }

    #[tokio::test]
    async fn search_quotes_hyphenated_tokens_for_fts5() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();

        store
            .writer
            .upsert_page(sample_page(
                ws,
                proj,
                "hyphen.md",
                "the ai-memory token should be searchable",
            ))
            .await
            .unwrap();

        let hits = store
            .reader
            .search_pages_for_project(ws, proj, "ai-memory".into(), 10, None)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path.as_str(), "hyphen.md");
    }

    const DIRECTORY_PATH_BODY: &str =
        "edited crates/ai-memory-store/src/reader.rs for the writer_actor in ai-memory";
    const DIRECTORY_PATH_QUERIES: [&str; 5] = [
        "reader.rs",
        "reader",
        "src/reader.rs",
        // Control: identifiers must still match as whole tokens.
        "ai-memory",
        "writer_actor",
    ];

    #[tokio::test]
    async fn search_finds_a_page_naming_a_file_with_its_directory() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "proj").await;
        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/edit.md", DIRECTORY_PATH_BODY))
            .await
            .unwrap();

        for query in DIRECTORY_PATH_QUERIES {
            let hits = store
                .reader
                .search_pages_for_project(ws, proj, query.into(), 10, None)
                .await
                .unwrap();
            assert_eq!(hits.len(), 1, "query {query:?}");
            assert_eq!(hits[0].path.as_str(), "notes/edit.md", "query {query:?}");
        }
    }

    #[tokio::test]
    async fn search_matches_the_parts_of_a_hyphenated_word() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "proj").await;
        let body = format!(
            "{DIRECTORY_PATH_BODY} the zebrafinch-marker-alpha tag and the zebra_finch_keeper log"
        );
        store
            .writer
            .upsert_page(sample_page(ws, proj, "markers.md", &body))
            .await
            .unwrap();

        // #2013: the content tokenizer keeps `-` and `_` inside tokens, so a
        // `zebrafinch-marker-alpha` mention indexed as one term and no
        // component word could reach it. Each part must now match on its own,
        // in the project scope and in the unscoped search alike.
        for query in ["alpha", "marker", "zebrafinch", "keeper"] {
            let hits = store
                .reader
                .search_pages_for_project(ws, proj, query.into(), 10, None)
                .await
                .unwrap();
            assert_eq!(hits.len(), 1, "query {query:?}");
            assert_eq!(hits[0].path.as_str(), "markers.md", "query {query:?}");

            let global = store
                .reader
                .search_pages(query.into(), 10, None)
                .await
                .unwrap();
            assert_eq!(global.len(), 1, "unscoped query {query:?}");
        }

        // The whole token keeps working as a single term (the reason the
        // tokenizer was left alone), and an unrelated word still finds nothing.
        for query in ["ai-memory", "zebrafinch-marker-alpha"] {
            let hits = store
                .reader
                .search_pages_for_project(ws, proj, query.into(), 10, None)
                .await
                .unwrap();
            assert_eq!(hits.len(), 1, "whole token {query:?}");
        }
        let misses = store
            .reader
            .search_pages_for_project(ws, proj, "zebrafinches".into(), 10, None)
            .await
            .unwrap();
        assert!(
            misses.is_empty(),
            "no false positives from the split column"
        );
    }

    #[tokio::test]
    async fn a_column_filter_matches_the_parts_of_a_hyphenated_word() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "proj").await;
        let mut titled = sample_page(ws, proj, "titled.md", "nothing to see here");
        titled.title = "my-payment-gateway".into();
        store.writer.upsert_page(titled).await.unwrap();
        store
            .writer
            .upsert_page(sample_page(
                ws,
                proj,
                "bodied.md",
                "the run-managed launcher",
            ))
            .await
            .unwrap();

        // #2013: `title:` and `body:` must reach the `_parts` twin, or a
        // filter narrows away the very hit the bare word finds. Each filter
        // keeps its own column: the title word does not match `body:`.
        for (query, expected) in [
            ("title:gateway", vec!["titled.md"]),
            ("body:managed", vec!["bodied.md"]),
            ("title:my-payment-gateway", vec!["titled.md"]),
            ("body:gateway", Vec::new()),
            ("title:managed", Vec::new()),
        ] {
            let hits = store
                .reader
                .search_pages_for_project(ws, proj, query.into(), 10, None)
                .await
                .unwrap();
            let paths: Vec<_> = hits.iter().map(|hit| hit.path.as_str()).collect();
            assert_eq!(paths, expected, "query {query:?}");
        }
    }

    #[tokio::test]
    async fn search_finds_an_observation_naming_a_file_with_its_directory() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "proj").await;
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::PostToolUse,
                    extension: None,
                    source_event: None,
                    title: "tool file".into(),
                    body: DIRECTORY_PATH_BODY.into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();

        for query in DIRECTORY_PATH_QUERIES {
            let hits = store
                .reader
                .search_observations_for_project(ws, proj, query.into(), 5)
                .await
                .unwrap();
            assert_eq!(hits.len(), 1, "query {query:?}");
            assert_eq!(hits[0].session_id, session_id, "query {query:?}");
        }
    }

    #[tokio::test]
    async fn linked_neighbor_hit_describes_the_page_not_its_heading() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();

        // A compiled page opens with its title and a structural heading. The
        // graph-neighbour path has no matched term to centre an excerpt on,
        // so before the descriptor fix its snippet was exactly this preamble.
        let body = concat!(
            "# Session 2026-04-20\n",
            "\n",
            "## Decisions\n",
            "\n",
            "Dropped the retry queue because the writer actor already serialises.\n",
        );
        store
            .writer
            .upsert_page(sample_page(ws, proj, "target.md", body))
            .await
            .unwrap();
        let mut source = sample_page(ws, proj, "source.md", "needle source content");
        source.links = vec![PagePath::new("target.md").unwrap().into()];
        store.writer.upsert_page(source).await.unwrap();

        let hits = store
            .reader
            .hybrid_search(
                ws,
                proj,
                "needle".into(),
                None,
                String::new(),
                String::new(),
                0,
                10,
                None,
                false,
            )
            .await
            .unwrap();
        let neighbor = hits
            .iter()
            .find(|h| h.path.as_str() == "target.md")
            .expect("linked neighbor should be included");
        assert_eq!(
            neighbor.snippet,
            "Dropped the retry queue because the writer actor already serialises.",
            "neighbour snippet should describe the page, not repeat its heading"
        );
    }

    /// The body a session page is synthesised with, minus the frontmatter.
    /// Written out in full because the point of the test below is what a
    /// reader can learn from this page *without* opening it.
    const SESSION_BODY: &str = concat!(
        "# Bound the scheduler queue\n",
        "\n",
        "## Session metadata\n",
        "\n",
        "- **session_id:** `9f2c1d0e`\n",
        "- **started_at:** 2026-08-24T10:00:00Z\n",
        "- **ended_at:** 2026-08-24T10:18:00Z\n",
        "- **observations:** 41\n",
        "\n",
        "## Prompts\n",
        "\n",
        "1. Bound the scheduler queue\n",
        "2. Make the backpressure test deterministic\n",
    );

    /// #513: `memory_handoff_cancel` takes an exact id and nothing exposed
    /// one, so an accumulated backlog was visible as a count and impossible
    /// to address. Oldest-first because the operator's question is which are
    /// stale.
    #[tokio::test]
    async fn open_handoffs_are_listed_oldest_first_and_exclude_accepted() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        let new_handoff = |agent: AgentKind| NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: None,
            from_agent: agent,
            to_agent: None,
            cwd: None,
            summary: "continue".into(),
            open_questions: Vec::new(),
            next_steps: Vec::new(),
            files_touched: Vec::new(),
            owner_user: None,
        };
        let first = store
            .writer
            .insert_handoff(sanitized(new_handoff(AgentKind::ClaudeCode)))
            .await
            .unwrap();
        let second = store
            .writer
            .insert_handoff(sanitized(new_handoff(AgentKind::Codex)))
            .await
            .unwrap();

        let open = store
            .reader
            .open_handoffs_for_project(ws, proj, 50)
            .await
            .unwrap();
        assert_eq!(open.len(), 2, "both handoffs are open");
        assert_eq!(
            open[0].id,
            first.to_string(),
            "oldest first: {:?}",
            open.iter().map(|h| &h.id).collect::<Vec<_>>()
        );
        assert_eq!(open[1].id, second.to_string());
        assert_eq!(open[0].from_agent, "claude-code");
        assert_eq!(open[1].from_agent, "codex");

        // The listing must answer "what is still pending", so an accepted
        // handoff has to drop out — otherwise it re-proposes work already
        // taken, which is the failure the backlog already causes.
        store
            .writer
            .accept_handoff(HandoffAcceptance {
                handoff_id: first,
                workspace_id: ws,
                project_id: proj,
                accepting_agent: AgentKind::Codex,
                accepting_session: None,
                accepting_user: None,
                owner_filter: ai_memory_core::OwnerFilter::Any,
                receiving_cwd: None,
            })
            .await
            .unwrap();
        let open = store
            .reader
            .open_handoffs_for_project(ws, proj, 50)
            .await
            .unwrap();
        assert_eq!(open.len(), 1, "the accepted handoff must not be listed");
        assert_eq!(open[0].id, second.to_string());
    }

    #[tokio::test]
    async fn a_written_summary_changes_what_the_descriptor_tells_the_reader() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();

        // Same page twice. The only difference is that one was written by a
        // path that fills `summary` and the other by one that does not.
        let mut without = sample_page(ws, proj, "without-summary.md", SESSION_BODY);
        without.title = "Bound the scheduler queue".into();
        store.writer.upsert_page(without).await.unwrap();

        let mut with = sample_page(ws, proj, "with-summary.md", SESSION_BODY);
        with.title = "Bound the scheduler queue".into();
        with.frontmatter_json = serde_json::json!({
            "summary": "2 prompts, 34 completed tool calls across Bash, Edit and Read, over 18m.",
        });
        store.writer.upsert_page(with).await.unwrap();

        let hits = store
            .reader
            .recent_pages_for_project(ws, proj, 10)
            .await
            .unwrap();
        let descriptor = |path: &str| {
            hits.iter()
                .find(|h| h.path.as_str() == path)
                .map(|h| h.snippet.clone())
                .unwrap_or_else(|| panic!("{path} should be listed"))
        };
        let without = descriptor("without-summary.md");
        let with = descriptor("with-summary.md");

        assert_ne!(without, with);

        // Without a summary the descriptor is the best the body affords: the
        // prompts after the first, since the first repeats the title. That is
        // real signal, and it is what #463 already delivers.
        assert!(
            without.contains("Make the backpressure test deterministic"),
            "body-derived descriptor should reach the prompts: {without:?}"
        );
        // What it cannot say is how much work the session was. Those counts
        // exist only at write time, and the summary is what carries them.
        assert!(
            !without.contains("34 completed tool calls"),
            "the body never states the totals: {without:?}"
        );
        assert!(
            with.contains("2 prompts") && with.contains("34 completed tool calls"),
            "summary-derived descriptor should state the session's shape: {with:?}"
        );
    }

    #[tokio::test]
    async fn frontmatter_summary_wins_over_the_body_lede() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();

        let mut page = sample_page(ws, proj, "curated.md", "Body prose that loses.");
        page.frontmatter_json = serde_json::json!({ "summary": "Curated one-liner." });
        store.writer.upsert_page(page).await.unwrap();

        let hits = store
            .reader
            .recent_pages_for_project(ws, proj, 10)
            .await
            .unwrap();
        let hit = hits
            .iter()
            .find(|h| h.path.as_str() == "curated.md")
            .expect("page should be listed");
        assert_eq!(hit.snippet, "Curated one-liner.");
    }

    #[tokio::test]
    async fn blank_frontmatter_summary_falls_back_to_the_body_lede() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();

        let mut page = sample_page(ws, proj, "blank.md", "Body prose that wins.");
        page.frontmatter_json = serde_json::json!({ "summary": "   " });
        store.writer.upsert_page(page).await.unwrap();

        let hits = store
            .reader
            .recent_pages_for_project(ws, proj, 10)
            .await
            .unwrap();
        let hit = hits
            .iter()
            .find(|h| h.path.as_str() == "blank.md")
            .expect("page should be listed");
        assert_eq!(hit.snippet, "Body prose that wins.");
    }

    #[tokio::test]
    async fn hybrid_search_includes_linked_neighbors() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();

        let target_id = store
            .writer
            .upsert_page(sample_page(ws, proj, "target.md", "neighbor-only content"))
            .await
            .unwrap();
        store
            .writer
            .store_embedding(
                target_id,
                f32_vec_to_bytes(&[1.0, 0.0]),
                "test".into(),
                "two-dim".into(),
                2,
            )
            .await
            .unwrap();
        let mut source = sample_page(ws, proj, "source.md", "needle source content");
        source.links = vec![PagePath::new("target.md").unwrap().into()];
        store.writer.upsert_page(source).await.unwrap();

        let hits = store
            .reader
            .hybrid_search(
                ws,
                proj,
                "needle".into(),
                None,
                String::new(),
                String::new(),
                0,
                10,
                None,
                false,
            )
            .await
            .unwrap();
        let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        assert!(paths.contains(&"source.md"));
        assert!(
            paths.contains(&"target.md"),
            "linked neighbor should be included"
        );

        let explained = store
            .reader
            .hybrid_search_explained(
                ws,
                proj,
                "needle".into(),
                None,
                String::new(),
                String::new(),
                0,
                10,
                None,
                false,
            )
            .await
            .unwrap();
        let explained_paths: Vec<&str> =
            explained.iter().map(|(hit, _)| hit.path.as_str()).collect();
        assert_eq!(paths, explained_paths, "explain must not change ranking");

        let (source_hit, source_details) = explained
            .iter()
            .find(|(hit, _)| hit.path.as_str() == "source.md")
            .unwrap();
        assert_eq!(source_details.fts_rank, Some(1));
        assert!(source_details.vector_rank.is_none());
        assert!(source_details.graph_rank.is_none());
        // #486: the hydrate must fill only what is empty. An FTS hit carries
        // a `snippet()` excerpt centred on the matched term, which is more
        // useful than the generic page descriptor — re-describing every hit
        // would quietly downgrade it, so the fix keys on an empty title.
        assert!(
            source_hit.snippet.contains("needle"),
            "an FTS hit must keep its term-centred excerpt, got {:?}",
            source_hit.snippet
        );

        let (target_hit, target_details) = explained
            .iter()
            .find(|(hit, _)| hit.path.as_str() == "target.md")
            .unwrap();
        assert!(target_details.fts_rank.is_none());
        assert!(target_details.vector_rank.is_none());
        assert_eq!(target_details.graph_rank, Some(1));
        let via = target_details.graph_via.as_ref().unwrap();
        assert_eq!(via.seed_path, "source.md");
        assert_eq!(via.direction, "outgoing");
        // P3: a plain `references` link carries no typed edge kind.
        assert_eq!(via.edge.as_deref(), None);

        for (hit, details) in [(source_hit, source_details), (target_hit, target_details)] {
            let authority = details.authority.unwrap();
            let expected_rank = -(details.fused * authority);
            assert!(
                (hit.rank - expected_rank).abs() < f64::EPSILON,
                "rank must equal -(fused * authority): {hit:?} {details:?}"
            );
            assert!(
                (details.fused
                    - (details.rrf.fts
                        + details.rrf.entity
                        + details.rrf.vector
                        + details.rrf.graph))
                    .abs()
                    < f64::EPSILON
            );
        }

        let vector_explained = store
            .reader
            .hybrid_search_explained(
                ws,
                proj,
                "needle".into(),
                Some(vec![1.0, 0.0]),
                "test".into(),
                "two-dim".into(),
                2,
                10,
                None,
                false,
            )
            .await
            .unwrap();
        let (_, target_vector_details) = vector_explained
            .iter()
            .find(|(hit, _)| hit.path.as_str() == "target.md")
            .unwrap();
        assert_eq!(target_vector_details.vector_rank, Some(1));
        assert_eq!(target_vector_details.cosine, Some(1.0));
        assert!(target_vector_details.rrf.vector > 0.0);

        // #486: a hit the vector stream ranked must still be describable.
        // The fusion map is built with `or_insert_with` and the vector loop
        // has only `(PageId, PagePath, f32)` to insert, so before the
        // post-fusion hydrate these came back as empty strings — and with a
        // reranker enabled an empty candidate is scored as an empty document
        // and can be truncated away. This test previously asserted the rank
        // and nothing about what the caller actually receives.
        let (target_vector_hit, _) = vector_explained
            .iter()
            .find(|(hit, _)| hit.path.as_str() == "target.md")
            .unwrap();
        assert!(
            !target_vector_hit.title.is_empty(),
            "a vector-ranked hit must carry a title, got {:?}",
            target_vector_hit.title
        );
        assert!(
            !target_vector_hit.snippet.is_empty(),
            "a vector-ranked hit must carry a snippet, got {:?}",
            target_vector_hit.snippet
        );
    }

    #[tokio::test]
    async fn structured_filters_hold_in_vector_and_both_graph_directions() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "filters", None)
            .await
            .unwrap();

        for path in ["kept/vector.md", "other/vector.md"] {
            let id = store
                .writer
                .upsert_page(sample_page(ws, proj, path, "vector-only content"))
                .await
                .unwrap();
            store
                .writer
                .store_embedding(
                    id,
                    f32_vec_to_bytes(&[1.0, 0.0]),
                    "test".into(),
                    "two-dim".into(),
                    2,
                )
                .await
                .unwrap();
        }
        let query_vector = [1.0, 0.0];
        let (vector_hits, _) = store
            .reader
            .hybrid_search_scopes(
                &[(ws, proj)],
                HybridSearch {
                    query: "no-lexical-match",
                    vector: Some(VectorQuery {
                        vector: &query_vector,
                        provider: "test",
                        model: "two-dim",
                        dim: 2,
                    }),
                    limit: 10,
                    expiry_cutoff_us: None,
                    include_superseded: false,
                    explain: true,
                    owner: &OwnerFilter::Any,
                    filter: PageFilter {
                        path_prefix: Some("kept/"),
                        ..PageFilter::default()
                    },
                },
            )
            .await
            .unwrap();
        assert_eq!(vector_hits.len(), 1, "{vector_hits:?}");
        assert_eq!(vector_hits[0].0.path.as_str(), "kept/vector.md");
        assert_eq!(
            vector_hits[0]
                .1
                .as_ref()
                .and_then(|details| details.vector_rank),
            Some(1)
        );

        let tagged = |path: &str, body: &str, tag: &str| {
            let mut page = sample_page(ws, proj, path, body);
            page.frontmatter_json = serde_json::json!({"tags": [tag]});
            page
        };
        let mut seed = tagged("graph/seed.md", "graphneedle source", "route");
        seed.links = vec![
            PagePath::new("graph/out.md").unwrap().into(),
            PagePath::new("graph/out-denied.md").unwrap().into(),
        ];
        store.writer.upsert_page(seed).await.unwrap();
        store
            .writer
            .upsert_page(tagged("graph/out.md", "outgoing target", "route"))
            .await
            .unwrap();
        store
            .writer
            .upsert_page(tagged(
                "graph/out-denied.md",
                "excluded outgoing target",
                "other",
            ))
            .await
            .unwrap();
        for (path, tag) in [("graph/in.md", "route"), ("graph/in-denied.md", "other")] {
            let mut incoming = tagged(path, "incoming pointer", tag);
            incoming.links = vec![PagePath::new("graph/seed.md").unwrap().into()];
            store.writer.upsert_page(incoming).await.unwrap();
        }

        let (graph_hits, _) = store
            .reader
            .hybrid_search_scopes(
                &[(ws, proj)],
                HybridSearch {
                    query: "graphneedle",
                    vector: None,
                    limit: 10,
                    expiry_cutoff_us: None,
                    include_superseded: false,
                    explain: true,
                    owner: &OwnerFilter::Any,
                    filter: PageFilter {
                        tag: Some("route"),
                        ..PageFilter::default()
                    },
                },
            )
            .await
            .unwrap();
        let graph_paths: std::collections::HashSet<_> = graph_hits
            .iter()
            .map(|(hit, _)| hit.path.as_str())
            .collect();
        assert_eq!(
            graph_paths,
            ["graph/seed.md", "graph/out.md", "graph/in.md"]
                .into_iter()
                .collect()
        );
        for path in ["graph/out.md", "graph/in.md"] {
            let details = graph_hits
                .iter()
                .find(|(hit, _)| hit.path.as_str() == path)
                .and_then(|(_, details)| details.as_ref())
                .unwrap();
            assert!(details.graph_rank.is_some(), "{path}: {details:?}");
        }
    }

    /// P3 (docs/design-hindsight-borrowings.md): a typed edge (`fixes`) is
    /// surfaced as the graph_via `edge` kind in explain. Ranking is untouched;
    /// only the explanation names why the neighbour was reached.
    #[tokio::test]
    async fn graph_via_reports_the_typed_edge_kind() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();

        store
            .writer
            .upsert_page(sample_page(ws, proj, "target.md", "neighbor-only content"))
            .await
            .unwrap();
        let mut source = sample_page(ws, proj, "source.md", "needle source content");
        source.links = vec![ai_memory_core::LinkTarget {
            workspace: None,
            project: None,
            path: PagePath::new("target.md").unwrap(),
            relation: Some(ai_memory_core::Relation::Fixes),
        }];
        store.writer.upsert_page(source).await.unwrap();

        let explained = store
            .reader
            .hybrid_search_explained(
                ws,
                proj,
                "needle".into(),
                None,
                String::new(),
                String::new(),
                0,
                10,
                None,
                false,
            )
            .await
            .unwrap();

        let (_, target_details) = explained
            .iter()
            .find(|(hit, _)| hit.path.as_str() == "target.md")
            .expect("the fixes-linked neighbour must surface via the graph stream");
        let via = target_details
            .graph_via
            .as_ref()
            .expect("target reached via the graph stream");
        assert_eq!(via.seed_path, "source.md");
        assert_eq!(
            via.edge.as_deref(),
            Some("fixes"),
            "the typed edge kind must be reported in explain"
        );
    }

    /// P2 (docs/design-hindsight-borrowings.md §3), ship scope for 2.2.0:
    /// evidence is substrate + explain surfacing ONLY. `hybrid_search_explained`
    /// reports `evidence_count`, but citing a page from two distinct sessions
    /// must not move the default (non-explained) path's ranking at all —
    /// same hit order, same `rank` scores, before and after evidence accrues.
    #[tokio::test]
    async fn hybrid_search_explained_reports_evidence_count_without_moving_default_ranking() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();

        let page_a = sample_page(ws, proj, "a.md", "evidence probe alpha content");
        let page_b = sample_page(ws, proj, "b.md", "evidence probe beta content");
        store.writer.upsert_page(page_a.clone()).await.unwrap();
        store.writer.upsert_page(page_b).await.unwrap();

        let query = || "evidence probe".to_string();
        let baseline = store
            .reader
            .hybrid_search(
                ws,
                proj,
                query(),
                None,
                String::new(),
                String::new(),
                0,
                10,
                None,
                false,
            )
            .await
            .unwrap();
        let baseline_paths: Vec<&str> = baseline.iter().map(|h| h.path.as_str()).collect();
        let baseline_ranks: Vec<f64> = baseline.iter().map(|h| h.rank).collect();

        // Cite `a.md` from two distinct sessions. The body/frontmatter are
        // byte-identical each time, so this hits the content short-circuit
        // (ops::upsert_page_in_tx) — same page id, no new version, nothing
        // that could feed `fused`/`authority` changes — and only the
        // `page_evidence` rows accrue.
        let mut with_evidence = page_a.clone();
        with_evidence.evidence = vec![PageEvidence {
            kind: PageEvidenceKind::Session,
            source_id: "session-1".into(),
            observations: Default::default(),
        }];
        store
            .writer
            .upsert_page(with_evidence.clone())
            .await
            .unwrap();
        with_evidence.evidence = vec![PageEvidence {
            kind: PageEvidenceKind::Session,
            source_id: "session-2".into(),
            observations: Default::default(),
        }];
        store.writer.upsert_page(with_evidence).await.unwrap();

        let after = store
            .reader
            .hybrid_search(
                ws,
                proj,
                query(),
                None,
                String::new(),
                String::new(),
                0,
                10,
                None,
                false,
            )
            .await
            .unwrap();
        let after_paths: Vec<&str> = after.iter().map(|h| h.path.as_str()).collect();
        let after_ranks: Vec<f64> = after.iter().map(|h| h.rank).collect();
        assert_eq!(
            baseline_paths, after_paths,
            "evidence must not reorder hits"
        );
        assert_eq!(
            baseline_ranks, after_ranks,
            "evidence must not change the rank score on the default path"
        );

        let explained = store
            .reader
            .hybrid_search_explained(
                ws,
                proj,
                query(),
                None,
                String::new(),
                String::new(),
                0,
                10,
                None,
                false,
            )
            .await
            .unwrap();
        let (_, a_details) = explained
            .iter()
            .find(|(hit, _)| hit.path.as_str() == "a.md")
            .unwrap();
        let (_, b_details) = explained
            .iter()
            .find(|(hit, _)| hit.path.as_str() == "b.md")
            .unwrap();
        assert_eq!(
            a_details.evidence_count,
            Some(2),
            "two distinct sessions cited a.md"
        );
        assert_eq!(
            b_details.evidence_count,
            Some(0),
            "b.md has no evidence rows — explained still reports Some(0), not None"
        );
        // Explain must still agree with the default path's own ordering.
        let explained_paths: Vec<&str> =
            explained.iter().map(|(hit, _)| hit.path.as_str()).collect();
        assert_eq!(
            after_paths, explained_paths,
            "explain must not change ranking"
        );
    }

    #[tokio::test]
    async fn observation_fts_finds_raw_fallback_hits() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id: ws,
                project_id: proj,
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
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "prompt".into(),
                    body: "the raw-only zebra detail lives here".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();

        let hits = store
            .reader
            .search_observations_for_project(ws, proj, "zebra".into(), 5)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, session_id);
        assert!(highlighted_snippet_html(&hits[0].snippet).contains("<mark>zebra</mark>"));

        let long_query = "aa bb cc dd ee ff gg hh ii jj kk ll zebra";
        let hits = store
            .reader
            .search_observations_for_project(ws, proj, long_query.into(), 5)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, session_id);
        assert!(highlighted_snippet_html(&hits[0].snippet).contains("<mark>zebra</mark>"));
    }

    /// The public writer API only accepts `Sanitized<NewObservation>`, and
    /// `Sanitized::new` is the single constructor — so a secret passed in an
    /// observation body cannot reach disk unscrubbed. This locks the typed
    /// boundary end-to-end: through the writer, into the SQLite `body` column.
    #[tokio::test]
    async fn insert_observation_boundary_scrubs_before_disk() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "Authorization: Bearer abcdef0123456789ABCDEF0123456789".into(),
                    body: "leaked Authorization: Bearer abcdef0123456789ABCDEF0123456789 in transcript"
                        .into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();

        let conn = Connection::open(store.db_path()).unwrap();
        let (title, body): (String, String) = conn
            .query_row("SELECT title, body FROM observations", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        for col in [&title, &body] {
            assert!(
                col.contains("[REDACTED:bearer_token]"),
                "expected scrub in: {col}"
            );
            assert!(
                !col.contains("abcdef0123"),
                "secret reached disk unscrubbed: {col}"
            );
        }
    }

    /// #1843: a keyed insert that fails leaves no `file_path` behind and frees
    /// its key, so the redelivery stores the path (AGENTS.md: new disk+SQL
    /// mutations need recovery tests).
    #[tokio::test]
    async fn a_failed_observation_insert_leaves_no_file_path_and_can_be_retried() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "project", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        let obs = || {
            Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::PostToolUse,
                    extension: None,
                    source_event: None,
                    title: "tool file".into(),
                    body: "tool_family: file".into(),
                    importance: 5,
                    file_path: Some("src/lib.rs".into()),
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            )
        };
        let conn = rusqlite::Connection::open(tmp.path().join("db/memory.sqlite")).unwrap();
        let rows_with_path = || -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM observations WHERE file_path IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        conn.execute_batch(
            "CREATE TRIGGER reject_file_path BEFORE INSERT ON observations \
             WHEN NEW.file_path IS NOT NULL BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .unwrap();
        assert!(
            store
                .writer
                .insert_observation_ingest(obs(), "entry-file".into())
                .await
                .is_err()
        );
        assert_eq!(rows_with_path(), 0, "the failed insert left a path behind");

        conn.execute_batch("DROP TRIGGER reject_file_path;")
            .unwrap();
        let retried = store
            .writer
            .insert_observation_ingest(obs(), "entry-file".into())
            .await
            .unwrap();
        assert!(
            matches!(retried, IngestObservationOutcome::Inserted(_)),
            "the rolled-back key is free for the redelivery"
        );
        assert_eq!(rows_with_path(), 1);
    }

    /// Ingest idempotency distinguishes pending and completed replays, scopes
    /// keys per project, and permits reuse after the TTL.
    #[tokio::test]
    async fn insert_observation_ingest_dedups_on_key() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj_a = store
            .writer
            .get_or_create_project(ws, "project-a", None)
            .await
            .unwrap();
        let proj_b = store
            .writer
            .get_or_create_project(ws, "project-b", None)
            .await
            .unwrap();
        let session_a = SessionId::new();
        let session_b = SessionId::new();
        let session_c = SessionId::new();
        for (session_id, project_id) in [
            (session_a, proj_a),
            (session_b, proj_b),
            (session_c, proj_a),
        ] {
            store
                .writer
                .begin_session(NewSession {
                    occurred_at: None,
                    id: session_id,
                    workspace_id: ws,
                    project_id,
                    agent_kind: AgentKind::ClaudeCode,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
        }
        let obs = |session_id, project_id| NewObservation {
            occurred_at: None,
            session_id,
            workspace_id: ws,
            project_id,
            kind: ObservationKind::UserPrompt,
            extension: None,
            source_event: None,
            title: "prompt".into(),
            body: "hello".into(),
            importance: 5,
            file_path: None,
            trust_class: None,
        };

        let first = store
            .writer
            .insert_observation_ingest(
                Sanitized::new(obs(session_a, proj_a), &Sanitizer::builtin()),
                "entry-1".into(),
            )
            .await
            .unwrap();
        assert!(matches!(first, IngestObservationOutcome::Inserted(_)));
        let pending = store
            .writer
            .insert_observation_ingest(
                Sanitized::new(obs(session_a, proj_a), &Sanitizer::builtin()),
                "entry-1".into(),
            )
            .await
            .unwrap();
        assert_eq!(pending, IngestObservationOutcome::ResumePending);
        assert!(
            !store
                .reader
                .ordinary_ingest_key_completed(
                    ws,
                    proj_a,
                    session_a,
                    AgentKind::ClaudeCode,
                    &OwnerFilter::Unattributed,
                    "entry-1",
                )
                .await
                .unwrap(),
            "an incomplete key must stay on the full replay path"
        );
        store
            .writer
            .complete_observation_ingest(proj_a, "entry-1".into())
            .await
            .unwrap();
        assert!(
            store
                .reader
                .ordinary_ingest_key_completed(
                    ws,
                    proj_a,
                    session_a,
                    AgentKind::ClaudeCode,
                    &OwnerFilter::Unattributed,
                    "entry-1",
                )
                .await
                .unwrap()
        );
        let complete = store
            .writer
            .insert_observation_ingest(
                Sanitized::new(obs(session_a, proj_a), &Sanitizer::builtin()),
                "entry-1".into(),
            )
            .await
            .unwrap();
        assert_eq!(complete, IngestObservationOutcome::AlreadyComplete);

        // The same untrusted token cannot suppress an event in another project.
        let other_project = store
            .writer
            .insert_observation_ingest(
                Sanitized::new(obs(session_b, proj_b), &Sanitizer::builtin()),
                "entry-1".into(),
            )
            .await
            .unwrap();
        assert!(matches!(
            other_project,
            IngestObservationOutcome::Inserted(_)
        ));
        let conn = Connection::open(store.db_path()).unwrap();
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM observations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 2, "replay must not append a row");

        // Sweep runs before lookup, so an expired current key can be reused
        // without waiting for an unrelated keyed insert.
        conn.execute(
            "UPDATE ingest_keys SET seen_at = 1 \
             WHERE project_id = ?1 AND key = 'entry-1'",
            params![proj_a.as_bytes()],
        )
        .unwrap();
        drop(conn);
        assert!(
            !store
                .reader
                .ordinary_ingest_key_completed(
                    ws,
                    proj_a,
                    session_a,
                    AgentKind::ClaudeCode,
                    &OwnerFilter::Unattributed,
                    "entry-1",
                )
                .await
                .unwrap(),
            "an expired ordinary key must fall through to be swept and inserted"
        );
        let reused = store
            .writer
            .insert_observation_ingest(
                Sanitized::new(obs(session_a, proj_a), &Sanitizer::builtin()),
                "entry-1".into(),
            )
            .await
            .unwrap();
        assert!(matches!(reused, IngestObservationOutcome::Inserted(_)));

        let recovery_key = format!("recovery_{}", "a".repeat(55));
        let recovery_first = store
            .writer
            .insert_observation_ingest(
                Sanitized::new(obs(session_a, proj_a), &Sanitizer::builtin()),
                recovery_key.clone(),
            )
            .await
            .unwrap();
        assert!(matches!(
            recovery_first,
            IngestObservationOutcome::Inserted(_)
        ));
        store
            .writer
            .complete_observation_ingest(proj_a, recovery_key.clone())
            .await
            .unwrap();
        assert!(
            !store
                .reader
                .ordinary_ingest_key_completed(
                    ws,
                    proj_a,
                    session_a,
                    AgentKind::ClaudeCode,
                    &OwnerFilter::Unattributed,
                    &recovery_key,
                )
                .await
                .unwrap(),
            "a recovery key still has to compare event identity"
        );
        let conn = Connection::open(store.db_path()).unwrap();
        conn.execute(
            "UPDATE ingest_keys SET seen_at = 1 WHERE project_id = ?1 AND key = ?2",
            params![proj_a.as_bytes(), recovery_key],
        )
        .unwrap();
        drop(conn);
        let recovery_replay = store
            .writer
            .insert_observation_ingest(
                Sanitized::new(obs(session_a, proj_a), &Sanitizer::builtin()),
                recovery_key.clone(),
            )
            .await
            .unwrap();
        assert_eq!(recovery_replay, IngestObservationOutcome::AlreadyComplete);
        assert!(matches!(
            store
                .writer
                .insert_observation_ingest(
                    Sanitized::new(obs(session_c, proj_a), &Sanitizer::builtin()),
                    recovery_key.clone(),
                )
                .await,
            Err(StoreError::SessionCollision)
        ));
        let mut changed = obs(session_a, proj_a);
        changed.body = "different event body".into();
        assert!(matches!(
            store
                .writer
                .insert_observation_ingest(
                    Sanitized::new(changed, &Sanitizer::builtin()),
                    recovery_key,
                )
                .await,
            Err(StoreError::SessionCollision)
        ));
        let conn = Connection::open(store.db_path()).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM observations WHERE project_id = ?1",
                params![proj_a.as_bytes()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            3,
            "a different session cannot preclaim or suppress a recovery key"
        );
    }

    #[tokio::test]
    async fn latest_completed_session_for_project_ignores_open_sessions() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        let first = SessionId::new();
        let open = SessionId::new();
        for id in [first, open] {
            store
                .writer
                .begin_session(NewSession {
                    occurred_at: None,
                    id,
                    workspace_id: ws,
                    project_id: proj,
                    agent_kind: AgentKind::OpenCode,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
        }
        store.writer.end_session(first, None).await.unwrap();

        assert_eq!(
            store
                .reader
                .latest_completed_session_for_project(ws, proj)
                .await
                .unwrap(),
            Some(first)
        );
    }

    #[tokio::test]
    async fn session_end_and_automatic_handoff_commit_atomically() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        let other = store
            .writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: Some("user:alice".into()),
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        let handoff = |project_id, owner: Option<&str>| NewHandoff {
            workspace_id: ws,
            project_id,
            from_session_id: Some(session_id),
            from_agent: AgentKind::Codex,
            to_agent: None,
            cwd: None,
            summary: "continue".into(),
            open_questions: Vec::new(),
            next_steps: Vec::new(),
            files_touched: Vec::new(),
            owner_user: owner.map(str::to_string),
        };

        assert!(
            store
                .writer
                .end_session_with_handoff(
                    session_id,
                    None,
                    sanitized(handoff(other, Some("user:alice"))),
                )
                .await
                .is_err(),
            "a mismatched handoff must reject the whole end transition"
        );
        assert_eq!(
            store
                .reader
                .session_end_disposition(session_id, ws, proj, AgentKind::Codex)
                .await
                .unwrap(),
            SessionEndDisposition::Open,
            "failed handoff insertion must leave the session open"
        );

        assert!(
            store
                .writer
                .end_session_with_handoff(
                    session_id,
                    None,
                    sanitized(handoff(proj, Some("user:bob"))),
                )
                .await
                .is_err(),
            "a mismatched owner must reject the whole end transition"
        );
        assert_eq!(
            store
                .reader
                .session_end_disposition(session_id, ws, proj, AgentKind::Codex)
                .await
                .unwrap(),
            SessionEndDisposition::Open,
            "an owner mismatch must leave the session open"
        );

        store
            .writer
            .end_session_with_handoff(
                session_id,
                None,
                sanitized(handoff(proj, Some("user:alice"))),
            )
            .await
            .unwrap();
        let conn = Connection::open(store.db_path()).unwrap();
        let ended: Option<i64> = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![session_id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        let handoffs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM handoffs WHERE from_session_id = ?1",
                params![session_id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(ended.is_some());
        assert_eq!(handoffs, 1);
    }

    #[tokio::test]
    async fn session_end_disposition_uses_observation_generation_not_wall_clock() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        assert_eq!(
            store
                .reader
                .session_end_disposition(session_id, ws, proj, AgentKind::ClaudeCode)
                .await
                .unwrap(),
            SessionEndDisposition::DropInvalid,
            "a missing session must not enter already-ended recovery"
        );
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        let other_proj = store
            .writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();
        assert_eq!(
            store
                .reader
                .session_end_disposition(session_id, ws, other_proj, AgentKind::ClaudeCode)
                .await
                .unwrap(),
            SessionEndDisposition::DropInvalid
        );
        assert_eq!(
            store
                .reader
                .session_end_disposition(session_id, ws, proj, AgentKind::Codex)
                .await
                .unwrap(),
            SessionEndDisposition::DropInvalid
        );
        let first_observation = store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "first".into(),
                    body: "initial work".into(),
                    importance: 8,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
        store.writer.end_session(session_id, None).await.unwrap();

        let conn = Connection::open(store.db_path()).unwrap();
        let ended_at: i64 = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![session_id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "UPDATE observations SET created_at = ?1 WHERE id = ?2",
            params![ended_at + 1_000_000, first_observation.as_bytes()],
        )
        .unwrap();
        assert_eq!(
            store
                .reader
                .session_end_disposition(session_id, ws, proj, AgentKind::ClaudeCode)
                .await
                .unwrap(),
            SessionEndDisposition::AlreadyEnded,
            "a covered observation must stay covered even if its timestamp is in the future"
        );

        let resumed_observation = store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::PostToolUse,
                    extension: None,
                    source_event: None,
                    title: "resumed".into(),
                    body: "new work".into(),
                    importance: 7,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
        conn.execute(
            "UPDATE observations SET created_at = 1 WHERE id = ?1",
            params![resumed_observation.as_bytes()],
        )
        .unwrap();
        assert_eq!(
            store
                .reader
                .session_end_disposition(session_id, ws, proj, AgentKind::ClaudeCode)
                .await
                .unwrap(),
            SessionEndDisposition::ReEndWithNewWork,
            "a new observation must trigger re-end even if its timestamp predates ended_at"
        );

        store.writer.end_session(session_id, None).await.unwrap();
        assert_eq!(
            store
                .reader
                .session_end_disposition(session_id, ws, proj, AgentKind::ClaudeCode)
                .await
                .unwrap(),
            SessionEndDisposition::AlreadyEnded,
            "stamping the new generation must make the re-end converge"
        );
    }

    #[tokio::test]
    async fn empty_resume_after_end_stays_already_ended_and_preserves_consolidation_generation() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        for (kind, title) in [
            (ObservationKind::SessionStart, "start"),
            (ObservationKind::UserPrompt, "initial work"),
            (ObservationKind::SessionEnd, "end"),
        ] {
            store
                .writer
                .insert_observation(Sanitized::new(
                    NewObservation {
                        occurred_at: None,
                        session_id,
                        workspace_id: ws,
                        project_id: proj,
                        kind,
                        extension: None,
                        source_event: None,
                        title: title.into(),
                        body: String::new(),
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
        assert!(
            store
                .writer
                .enqueue_session_consolidation(ws, proj, session_id)
                .await
                .unwrap(),
            "first end enqueues generation 3"
        );

        // Empty resume appends only SessionStart (no prompt or tool call).
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::SessionStart,
                    extension: None,
                    source_event: None,
                    title: "resume".into(),
                    body: String::new(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();

        assert_eq!(
            store
                .reader
                .session_end_disposition(session_id, ws, proj, AgentKind::ClaudeCode)
                .await
                .unwrap(),
            SessionEndDisposition::AlreadyEnded,
            "a lifecycle-only resume must not classify as ReEndWithNewWork (#2504)"
        );
        assert!(
            !store
                .writer
                .enqueue_session_consolidation(ws, proj, session_id)
                .await
                .unwrap(),
            "AlreadyEnded recovery after an empty resume must not enqueue a duplicate job"
        );
        let conn = Connection::open(store.db_path()).unwrap();
        let jobs: Vec<(u64, String)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT generation, state FROM session_consolidation_jobs \
                     WHERE session_id = ?1 ORDER BY generation ASC",
                )
                .unwrap();
            stmt.query_map(params![session_id.as_bytes()], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
        };
        assert_eq!(
            jobs,
            vec![(3, "pending".to_string())],
            "existing pending job must remain pending and not be superseded by SessionStart"
        );

        // Crash-recovery control: if no job existed for the ended generation,
        // recovery enqueues generation = ended_observation_count (3), not live count (4).
        conn.execute(
            "DELETE FROM session_consolidation_jobs WHERE session_id = ?1",
            params![session_id.as_bytes()],
        )
        .unwrap();
        assert!(
            store
                .writer
                .enqueue_session_consolidation(ws, proj, session_id)
                .await
                .unwrap(),
            "crash recovery must still enqueue when the ended generation has no job"
        );
        let recovered_gen: u64 = conn
            .query_row(
                "SELECT generation FROM session_consolidation_jobs WHERE session_id = ?1",
                params![session_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            recovered_gen, 3,
            "recovered job must use ended_observation_count, not live COUNT(*)"
        );

        // Later substantive work triggers ReEndWithNewWork and a new generation.
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "follow-up".into(),
                    body: "real work".into(),
                    importance: 8,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
        assert_eq!(
            store
                .reader
                .session_end_disposition(session_id, ws, proj, AgentKind::ClaudeCode)
                .await
                .unwrap(),
            SessionEndDisposition::ReEndWithNewWork
        );
        store.writer.end_session(session_id, None).await.unwrap();
        assert!(
            store
                .writer
                .enqueue_session_consolidation(ws, proj, session_id)
                .await
                .unwrap(),
            "re-end with substantive work must enqueue the new generation"
        );
        let max_gen: u64 = conn
            .query_row(
                "SELECT MAX(generation) FROM session_consolidation_jobs WHERE session_id = ?1",
                params![session_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(max_gen, 5);
    }

    #[tokio::test]
    async fn post_prune_empty_resume_stays_already_ended_while_new_work_re_ends() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        let old_ts = jiff::Timestamp::from_second(1_700_000_000).unwrap();
        let recent_ts = jiff::Timestamp::from_second(1_750_000_000).unwrap();
        for (kind, title, ts) in [
            (ObservationKind::SessionStart, "start", old_ts),
            (ObservationKind::UserPrompt, "old prompt", old_ts),
            (ObservationKind::PostToolUse, "Edit", recent_ts),
            (ObservationKind::SessionEnd, "end", recent_ts),
        ] {
            store
                .writer
                .insert_observation(Sanitized::new(
                    NewObservation {
                        occurred_at: Some(ts.as_microsecond()),
                        session_id,
                        workspace_id: ws,
                        project_id: proj,
                        kind,
                        extension: None,
                        source_event: None,
                        title: title.into(),
                        body: String::new(),
                        importance: 5,
                        file_path: None,
                        trust_class: None,
                    },
                    &Sanitizer::builtin(),
                ))
                .await
                .unwrap();
        }
        // Record a session page and link it via end_session so observation
        // pruning considers the session eligible.
        let page_id = store
            .writer
            .upsert_page(sample_page(
                ws,
                proj,
                &format!("sessions/{session_id}.md"),
                "Consolidated",
            ))
            .await
            .unwrap();
        store
            .writer
            .end_session(session_id, Some(page_id))
            .await
            .unwrap();

        let cutoff_us = jiff::Timestamp::from_second(1_725_000_000)
            .unwrap()
            .as_microsecond();
        let mut conn = Connection::open(store.db_path()).unwrap();
        let outcome =
            ops::prune_consolidated_observations(&mut conn, ws, proj, cutoff_us, 100).unwrap();
        assert_eq!(outcome.deleted, 2, "prunes the two old observations");
        assert_eq!(outcome.sessions_resynced, 1);

        // Empty resume after pruning must still classify as AlreadyEnded.
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::SessionStart,
                    extension: None,
                    source_event: None,
                    title: "empty resume".into(),
                    body: String::new(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
        assert_eq!(
            store
                .reader
                .session_end_disposition(session_id, ws, proj, AgentKind::ClaudeCode)
                .await
                .unwrap(),
            SessionEndDisposition::AlreadyEnded,
            "post-prune empty resume must stay AlreadyEnded"
        );

        // New substantive prompt after pruning must still trigger ReEndWithNewWork.
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "new prompt after prune".into(),
                    body: "real work".into(),
                    importance: 8,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
        assert_eq!(
            store
                .reader
                .session_end_disposition(session_id, ws, proj, AgentKind::ClaudeCode)
                .await
                .unwrap(),
            SessionEndDisposition::ReEndWithNewWork,
            "post-prune substantive work must trigger ReEndWithNewWork"
        );
    }

    #[tokio::test]
    async fn auto_improve_scheduler_candidates_respect_watermark_age_and_runs() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        delete_scheduler_state(&store, ws, proj);

        let historical = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: historical,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::OpenCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store.writer.end_session(historical, None).await.unwrap();

        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();
        // Restart/idempotency: the second call must not reset the watermark.
        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(1)).await;

        let fresh_after_watermark = SessionId::new();
        let open_after_watermark = SessionId::new();
        for id in [fresh_after_watermark, open_after_watermark] {
            store
                .writer
                .begin_session(NewSession {
                    occurred_at: None,
                    id,
                    workspace_id: ws,
                    project_id: proj,
                    agent_kind: AgentKind::OpenCode,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
        }
        store
            .writer
            .end_session(fresh_after_watermark, None)
            .await
            .unwrap();

        assert!(
            store
                .reader
                .auto_improve_candidate_sessions(ws, proj, 86_400, 10)
                .await
                .unwrap()
                .is_empty(),
            "too-fresh completed sessions must not be candidates"
        );

        let candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].session_id, fresh_after_watermark);

        assert!(
            store
                .writer
                .claim_auto_improve_scheduler_session(
                    ws,
                    proj,
                    candidates[0].session_id,
                    candidates[0].ended_at,
                )
                .await
                .unwrap(),
            "first scheduler claim should be recorded"
        );
        assert!(
            !store
                .writer
                .claim_auto_improve_scheduler_session(
                    ws,
                    proj,
                    candidates[0].session_id,
                    candidates[0].ended_at,
                )
                .await
                .unwrap(),
            "duplicate scheduler claims should be rejected"
        );
        assert!(
            store
                .reader
                .auto_improve_candidate_sessions(ws, proj, 0, 10)
                .await
                .unwrap()
                .is_empty(),
            "claimed sessions must not be retried if review fails before staging"
        );

        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        let reviewed_after_watermark = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: reviewed_after_watermark,
                workspace_id: ws,
                project_id: proj,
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
            .end_session(reviewed_after_watermark, None)
            .await
            .unwrap();

        store
            .writer
            .stage_auto_improve_run(StageAutoImproveRun {
                sanitizer: Sanitizer::builtin(),
                workspace_id: ws,
                project_id: proj,
                session_id: Some(reviewed_after_watermark),
                provider: Some("none".into()),
                model: Some("none".into()),
                summary: Some("reviewed".into()),
                warnings_json: serde_json::json!([]),
                rejected_candidates_json: serde_json::json!([]),
                config_json: serde_json::json!({ "trigger": "scheduler" }),
                proposal_actor: ActorContext {
                    agent: Some("auto_improve".into()),
                    ..ActorContext::default()
                },
                proposals: Vec::new(),
            })
            .await
            .unwrap();

        assert!(
            store
                .reader
                .auto_improve_candidate_sessions(ws, proj, 0, 10)
                .await
                .unwrap()
                .is_empty(),
            "any recorded run row suppresses scheduler retry for v1"
        );
    }

    #[tokio::test]
    async fn auto_improve_scheduler_state_and_candidates_are_per_project() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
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
            delete_scheduler_state(&store, ws, project_id);
        }

        for project_id in [first_project, second_project] {
            let historical = SessionId::new();
            store
                .writer
                .begin_session(NewSession {
                    occurred_at: None,
                    id: historical,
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
            store.writer.end_session(historical, None).await.unwrap();
        }

        for scope in store.reader.list_all_scopes().await.unwrap() {
            store
                .writer
                .ensure_auto_improve_scheduler_state(scope.workspace_id, scope.project_id)
                .await
                .unwrap();
        }

        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        let mut expected = Vec::new();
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
            expected.push((project_id, session_id));
        }

        for (project_id, session_id) in expected {
            let candidates = store
                .reader
                .auto_improve_candidate_sessions(ws, project_id, 0, 10)
                .await
                .unwrap();
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].session_id, session_id);
        }
    }

    #[tokio::test]
    async fn get_or_create_project_initializes_scheduler_state_before_first_session() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "brand-new", None)
            .await
            .unwrap();

        let first_session = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: first_session,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::OpenCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store.writer.end_session(first_session, None).await.unwrap();

        let candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].session_id, first_session);
    }

    #[tokio::test]
    async fn auto_improve_scheduler_claims_do_not_skip_same_ended_at_sessions() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        let first = SessionId::new();
        let second = SessionId::new();
        for id in [first, second] {
            store
                .writer
                .begin_session(NewSession {
                    occurred_at: None,
                    id,
                    workspace_id: ws,
                    project_id: proj,
                    agent_kind: AgentKind::OpenCode,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
            store.writer.end_session(id, None).await.unwrap();
        }

        let same_ended_at = jiff::Timestamp::now().as_microsecond();
        let conn = Connection::open(store.db_path()).unwrap();
        conn.execute(
            "UPDATE sessions SET ended_at = ?1 WHERE id IN (?2, ?3)",
            params![same_ended_at, first.as_bytes(), second.as_bytes()],
        )
        .unwrap();

        let candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 2);
        assert!(
            store
                .writer
                .claim_auto_improve_scheduler_session(
                    ws,
                    proj,
                    candidates[0].session_id,
                    candidates[0].ended_at,
                )
                .await
                .unwrap()
        );

        let remaining = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert_eq!(remaining.len(), 1);
        assert_ne!(remaining[0].session_id, candidates[0].session_id);
        assert_eq!(remaining[0].ended_at, same_ended_at);
    }

    /// Begin a session whose whole activity is in the past (`occurred_at`
    /// stamps `started_at` and every observation's `created_at`), so a later
    /// `close_abandoned_sessions` cutoff can reach it without touching any
    /// row directly.
    async fn aged_open_session(
        store: &Store,
        ws: WorkspaceId,
        proj: ProjectId,
        last_activity_us: i64,
        observations: usize,
    ) -> SessionId {
        let session = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: Some(last_activity_us),
                id: session,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::OpenCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        for i in 0..observations {
            store
                .writer
                .insert_observation(Sanitized::new(
                    NewObservation {
                        occurred_at: Some(last_activity_us + i as i64),
                        session_id: session,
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
                        body: "durable work".into(),
                        importance: 5,
                        file_path: None,
                        trust_class: None,
                    },
                    &Sanitizer::builtin(),
                ))
                .await
                .unwrap();
        }
        session
    }

    /// Read a session's persisted auto-improvement claim
    /// `(last_error, attempts, last_failed_at)`, or `None` when no claim row
    /// exists.
    fn auto_improve_claim_row(
        store: &Store,
        session: SessionId,
    ) -> Option<(Option<String>, u32, Option<i64>)> {
        let conn = Connection::open(store.db_path()).unwrap();
        match conn.query_row(
            "SELECT last_error, attempts, last_failed_at \
             FROM auto_improve_scheduler_claims WHERE session_id = ?1",
            params![session.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ) {
            Ok(row) => Some(row),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => panic!("claim read failed: {e}"),
        }
    }

    /// The abandoned-session sweep must not queue an LLM review: a session it
    /// closes gets a parked claim in the same transaction and stays out of
    /// `auto_improve_candidate_sessions`. The control — a session ended by a
    /// real `SessionEnd` in the same project — stays a candidate.
    #[tokio::test]
    async fn abandoned_sweep_closed_session_is_not_an_auto_improve_candidate() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "abandoned-sweep", None)
            .await
            .unwrap();
        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();

        let now = jiff::Timestamp::now().as_microsecond();
        let one_hour_us = 3_600 * 1_000_000;
        let swept = aged_open_session(&store, ws, proj, now - 49 * one_hour_us, 4).await;

        let control = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: control,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::OpenCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store.writer.end_session(control, None).await.unwrap();

        let closed = store
            .writer
            .close_abandoned_sessions(now - 48 * one_hour_us)
            .await
            .unwrap();
        assert_eq!(closed, 1, "only the stale open session must close");

        let candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert_eq!(
            candidates.len(),
            1,
            "the sweep-closed session must not be a candidate"
        );
        assert_eq!(candidates[0].session_id, control);

        let (last_error, attempts, last_failed_at) = auto_improve_claim_row(&store, swept)
            .expect("the sweep must park a claim for the closed session");
        assert_eq!(last_error.as_deref(), Some(ABANDONED_SWEEP_CLAIM_ERROR));
        assert_eq!(attempts, AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS);
        assert!(
            last_failed_at.is_some(),
            "a parked claim must carry its park time"
        );
    }

    #[tokio::test]
    async fn heuristic_backfill_rechecks_scope_page_and_queue_before_enqueue() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let writer = &store.writer;
        let ws = writer.get_or_create_workspace("default").await.unwrap();
        let proj = writer
            .get_or_create_project(ws, "demo", None)
            .await
            .unwrap();
        let other = writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();
        let now = jiff::Timestamp::now().as_microsecond();
        let mut ids = Vec::new();
        for (project, count) in [(proj, 3), (proj, 3), (other, 3), (proj, 2), (proj, 3)] {
            let sid = aged_open_session(&store, ws, project, now - 100, count).await;
            let mut page = sample_page(
                ws,
                project,
                &format!("sessions/{sid}.md"),
                "Synthetic work\n\n_Synthesised by ai-memory (M3, no-LLM heuristic)._\n",
            );
            page.tier = Tier::Episodic;
            page.frontmatter_json = serde_json::json!({"session_id":sid});
            let page_id = writer.upsert_page(page).await.unwrap();
            if ids.len() < 4 {
                writer.end_session(sid, Some(page_id)).await.unwrap();
            }
            ids.push(sid);
        }
        let preview = || {
            store
                .reader
                .heuristic_consolidation_candidates(ws, proj, 3, 10)
        };
        let first = preview().await.unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(first, preview().await.unwrap());
        assert_eq!(
            store
                .reader
                .heuristic_consolidation_candidates(ws, proj, 3, 1)
                .await
                .unwrap(),
            first[..1]
        );
        assert!(
            writer
                .enqueue_heuristic(ws, proj, 3, vec![])
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            writer
                .enqueue_heuristic(ws, proj, 3, ids[2..].to_vec())
                .await
                .unwrap()
                .is_empty()
        );
        writer
            .upsert_page(sample_page(
                ws,
                proj,
                &format!("sessions/{}.md", ids[0]),
                "edited",
            ))
            .await
            .unwrap();
        assert_eq!(
            writer
                .enqueue_heuristic(ws, proj, 3, ids.clone())
                .await
                .unwrap(),
            vec![ids[1]]
        );
        assert!(
            writer
                .enqueue_heuristic(ws, proj, 3, ids)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(preview().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn summary_backfill_unlocks_retention_and_converges() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "backfill", None)
            .await
            .unwrap();
        let now = jiff::Timestamp::now().as_microsecond();
        let day = 86_400_000_000;
        let sid = aged_open_session(&store, ws, proj, now - 60 * day, 4).await;
        assert_eq!(
            store
                .writer
                .close_abandoned_sessions(now - 30 * day)
                .await
                .unwrap(),
            1
        );
        // The current sweep already stamps a watermark. Model pre-existing rows
        // by resetting only that field to the historic value.
        let db = rusqlite::Connection::open(store.db_path()).unwrap();
        db.execute(
            "UPDATE sessions SET ended_observation_count = 0 WHERE id = ?1",
            [sid.as_bytes()],
        )
        .unwrap();
        let prune = || {
            store
                .writer
                .prune_consolidated_observations(ws, proj, now - 30 * day, 100)
        };
        assert_eq!(prune().await.unwrap().deleted, 0);

        let selected = store
            .reader
            .session_summary_backfill_candidates(now - 30 * day, 200, None, None)
            .await
            .unwrap();
        assert_eq!(selected.len(), 1);
        let candidate = &selected[0];
        assert_eq!(candidate.session_id, sid);
        let page = backfill_test_page(ws, proj, sid);
        let result = store
            .writer
            .backfill_session_summary(candidate.clone(), Some(page))
            .await
            .unwrap();
        let ConditionalUpsert::Upserted(page_id) = result else {
            panic!("expected summary page")
        };
        let (actual, watermark, ended): (Vec<u8>, i64, i64) = db.query_row(
            "SELECT summary_page_id, ended_observation_count, ended_at FROM sessions WHERE id = ?1",
            [sid.as_bytes()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).unwrap();
        assert_eq!(actual.as_slice(), page_id.as_bytes());
        let deleted = prune().await.unwrap().deleted;
        assert_eq!(deleted, 4, "retention needs the backfilled watermark");
        assert_eq!(watermark, 4);
        assert_eq!(ended, candidate.ended_at);
        assert!(
            store
                .reader
                .session_summary_backfill_candidates(now - 30 * day, 200, None, None)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn summary_backfill_watermark_keeps_a_resumed_session_consolidatable() {
        let (_tmp, store, ws, proj, cutoff, sessions) = backfill_fixture(1).await;
        let sid = sessions[0];
        let candidates = store
            .reader
            .session_summary_backfill_candidates(cutoff, 200, Some((ws, proj)), None)
            .await
            .unwrap();
        let generation = candidates[0].observation_count;
        assert!(apply_backfill_test_page(&store, &candidates[0]).await);
        assert_eq!(
            store
                .reader
                .session_end_disposition(sid, ws, proj, AgentKind::OpenCode)
                .await
                .unwrap(),
            SessionEndDisposition::AlreadyEnded,
            "the backfill must not reopen the session"
        );

        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: Some(cutoff + 1_000),
                    session_id: sid,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "Resumed prompt".into(),
                    body: "New work after the backfill.".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
        assert_eq!(
            store
                .reader
                .session_end_disposition(sid, ws, proj, AgentKind::OpenCode)
                .await
                .unwrap(),
            SessionEndDisposition::ReEndWithNewWork,
            "the backfilled watermark must still tell a resumed generation apart"
        );
        store.writer.end_session(sid, None).await.unwrap();
        assert!(
            store
                .writer
                .enqueue_session_consolidation(ws, proj, sid)
                .await
                .unwrap(),
            "resumed work must get its own consolidation job"
        );
        let db = Connection::open(store.db_path()).unwrap();
        let jobs: Vec<i64> = db
            .prepare("SELECT generation FROM session_consolidation_jobs WHERE session_id = ?1")
            .unwrap()
            .query_map([sid.as_bytes()], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(jobs, vec![generation + 1]);
        assert!(
            !store
                .writer
                .enqueue_session_consolidation(ws, proj, sid)
                .await
                .unwrap(),
            "the same generation must not queue twice"
        );
    }

    #[tokio::test]
    async fn summary_backfill_cas_preserves_a_competing_summary_pointer() {
        let (_tmp, store, ws, proj, cutoff, sessions) = backfill_fixture(2).await;
        let candidates = store
            .reader
            .session_summary_backfill_candidates(cutoff, 200, None, None)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 2);
        let stale = &candidates[0];
        let mut winner = backfill_test_page(ws, proj, stale.session_id);
        winner.path = PagePath::new("sessions/concurrent-summary.md").unwrap();
        let winner = store.writer.upsert_page(winner).await.unwrap();
        // A competing end can stamp a pointer without changing the selected
        // path, timestamp or generation. Isolate exactly that interleaving.
        let db = rusqlite::Connection::open(store.db_path()).unwrap();
        db.execute(
            "UPDATE sessions SET summary_page_id = ?1 WHERE id = ?2",
            rusqlite::params![winner.as_bytes(), stale.session_id.as_bytes()],
        )
        .unwrap();

        assert_backfill_race_loses(&store, stale).await;
        let pointer: Vec<u8> = db
            .query_row(
                "SELECT summary_page_id FROM sessions WHERE id = ?1",
                [stale.session_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pointer.as_slice(), winner.as_bytes());
        assert!(apply_backfill_test_page(&store, &candidates[1]).await);
        assert_eq!(stale.session_id, sessions[0]);
    }

    #[tokio::test]
    async fn summary_backfill_cas_rejects_late_observations_across_scopes() {
        let (_tmp, store, ws, proj, cutoff, sessions) = backfill_fixture(2).await;
        let candidates = store
            .reader
            .session_summary_backfill_candidates(cutoff, 200, None, None)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 2);
        let stale = &candidates[0];
        assert_eq!(stale.session_id, sessions[0]);
        let other = store
            .writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: Some(cutoff - 5),
                    session_id: stale.session_id,
                    workspace_id: ws,
                    project_id: other,
                    kind: ObservationKind::Stop,
                    extension: None,
                    source_event: None,
                    title: "Late observation".into(),
                    body: String::new(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
        assert_backfill_race_loses(&store, stale).await;
        assert!(apply_backfill_test_page(&store, &candidates[1]).await);

        let fresh = store
            .reader
            .session_summary_backfill_candidates(cutoff, 200, Some((ws, proj)), None)
            .await
            .unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].observation_count, stale.observation_count + 1);
        assert!(apply_backfill_test_page(&store, &fresh[0]).await);
        // The home summary covers only home observations.
        assert_eq!(
            store
                .writer
                .prune_consolidated_observations(ws, other, cutoff, 100)
                .await
                .unwrap()
                .deleted,
            0
        );
    }

    #[tokio::test]
    async fn summary_backfill_skips_a_late_job_and_a_purged_session() {
        let (_tmp, store, ws, proj, cutoff, _) = backfill_fixture(3).await;
        let candidates = store
            .reader
            .session_summary_backfill_candidates(cutoff, 200, None, None)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 3);
        let (queued, purged) = (&candidates[0], &candidates[1]);
        assert!(
            store
                .writer
                .enqueue_session_consolidation(ws, proj, queued.session_id)
                .await
                .unwrap()
        );
        store
            .writer
            .purge_session(
                ws,
                proj,
                purged.session_id,
                None,
                Compaction::Skip,
                PurgeMode::Commit,
            )
            .await
            .unwrap();
        assert_backfill_race_loses(&store, queued).await;
        assert_backfill_race_loses(&store, purged).await;
        let retry = store
            .reader
            .session_summary_backfill_candidates(cutoff, 200, None, None)
            .await
            .unwrap();
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].session_id, candidates[2].session_id);
        assert!(apply_backfill_test_page(&store, &retry[0]).await);
    }

    #[tokio::test]
    async fn summary_backfill_selects_only_ended_nonempty_sessions_strictly_before_cutoff() {
        let (_tmp, store, ws, proj, cutoff, sessions) = backfill_fixture(1).await;
        aged_open_session(&store, ws, proj, cutoff - 2_000, 0).await;
        let exactly_at_cutoff = aged_open_session(&store, ws, proj, cutoff, 1).await;
        assert_eq!(
            store
                .writer
                .close_abandoned_sessions(cutoff + 1)
                .await
                .unwrap(),
            2
        );
        aged_open_session(&store, ws, proj, cutoff - 3_000, 2).await;
        let selected = store
            .reader
            .session_summary_backfill_candidates(cutoff, 200, Some((ws, proj)), None)
            .await
            .unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|candidate| candidate.session_id)
                .collect::<Vec<_>>(),
            sessions
        );

        let later = store
            .reader
            .session_summary_backfill_candidates(cutoff + 1, 200, None, None)
            .await
            .unwrap();
        assert_eq!(later.len(), 2);
        assert_eq!(later[1].session_id, exactly_at_cutoff);
        assert!(!later[1].substantive);
    }

    #[tokio::test]
    async fn summary_backfill_excludes_tombstones_before_taking_the_limit() {
        let (_tmp, store, ws, proj, cutoff, sessions) = backfill_fixture(2).await;
        let db = rusqlite::Connection::open(store.db_path()).unwrap();
        // Model a tombstone alongside a historical row, even though today's
        // purge removes the row. The limit must apply after tombstone filtering.
        db.execute("INSERT INTO purged_sessions (session_id, workspace_id, project_id, purged_at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![sessions[0].as_bytes(), ws.as_bytes(), proj.as_bytes(), cutoff]).unwrap();
        let candidates = store
            .reader
            .session_summary_backfill_candidates(cutoff, 1, Some((ws, proj)), None)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(
            candidates[0].session_id, sessions[1],
            "the oldest row is tombstoned"
        );
        db.execute("INSERT INTO purged_scopes (workspace_id, project_id, purged_at) VALUES (?1, zeroblob(16), ?2)",
            rusqlite::params![ws.as_bytes(), cutoff]).unwrap();
        assert_backfill_race_loses(&store, &candidates[0]).await;
        assert!(
            store
                .reader
                .session_summary_backfill_candidates(cutoff, 1, None, None)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn summary_backfill_preserves_a_new_page_and_rejects_foreign_pages() {
        let (_tmp, store, ws, proj, cutoff, _) = backfill_fixture(3).await;
        let candidates = store
            .reader
            .session_summary_backfill_candidates(cutoff, 200, None, None)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 3);
        let stale = &candidates[0];
        let page = backfill_test_page(ws, proj, stale.session_id);
        let winner = store.writer.upsert_page(page.clone()).await.unwrap();
        assert!(!apply_backfill_test_page(&store, stale).await);
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj, page.path.to_string())
                .await
                .unwrap(),
            Some(winner)
        );

        let foreign = &candidates[1];
        let other = store
            .writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();
        let wrong_page = backfill_test_page(ws, other, foreign.session_id);
        store.writer.upsert_page(wrong_page.clone()).await.unwrap();
        assert!(matches!(
            store
                .writer
                .backfill_session_summary(foreign.clone(), Some(wrong_page))
                .await
                .unwrap(),
            ConditionalUpsert::Mismatch { .. }
        ));
        assert!(matches!(
            store
                .writer
                .backfill_session_summary(foreign.clone(), None)
                .await
                .unwrap(),
            ConditionalUpsert::Mismatch { .. }
        ));
        assert!(apply_backfill_test_page(&store, foreign).await);

        let conflict = &candidates[2];
        let mut wrong_session = backfill_test_page(ws, proj, conflict.session_id);
        wrong_session.frontmatter_json = serde_json::json!({"session_id": foreign.session_id.to_string(), "consolidated_by": "agent"});
        let wrong_id = store.writer.upsert_page(wrong_session).await.unwrap();
        let remaining = store
            .reader
            .session_summary_backfill_candidates(cutoff, 200, None, None)
            .await
            .unwrap();
        assert_eq!(remaining[1].seen_page_id, Some(wrong_id));
        assert!(!apply_backfill_test_page(&store, &remaining[1]).await);
        assert!(matches!(
            store
                .writer
                .backfill_session_summary(remaining[1].clone(), None)
                .await
                .unwrap(),
            ConditionalUpsert::Mismatch { .. }
        ));
    }

    async fn backfill_fixture(
        count: usize,
    ) -> (TempDir, Store, WorkspaceId, ProjectId, i64, Vec<SessionId>) {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "backfill", None)
            .await
            .unwrap();
        let now = jiff::Timestamp::now().as_microsecond();
        let cutoff = now - 30 * 86_400_000_000;
        let mut sessions = Vec::new();
        for index in 0..count {
            sessions.push(
                aged_open_session(&store, ws, proj, cutoff - 1_000 + 10 * index as i64, 3).await,
            );
        }
        assert_eq!(
            store.writer.close_abandoned_sessions(cutoff).await.unwrap() as usize,
            count
        );
        (tmp, store, ws, proj, cutoff, sessions)
    }

    async fn apply_backfill_test_page(
        store: &Store,
        candidate: &SessionSummaryBackfillCandidate,
    ) -> bool {
        let page = backfill_test_page(
            candidate.workspace_id,
            candidate.project_id,
            candidate.session_id,
        );
        matches!(
            store
                .writer
                .backfill_session_summary(candidate.clone(), Some(page))
                .await
                .unwrap(),
            ConditionalUpsert::Upserted(_)
        )
    }

    async fn assert_backfill_race_loses(
        store: &Store,
        candidate: &SessionSummaryBackfillCandidate,
    ) {
        assert!(
            !apply_backfill_test_page(store, candidate).await,
            "a stale candidate must lose"
        );
        assert!(
            store
                .reader
                .latest_page_id_by_ids(
                    candidate.workspace_id,
                    candidate.project_id,
                    format!("sessions/{}.md", candidate.session_id)
                )
                .await
                .unwrap()
                .is_none(),
            "the failed stamp must roll the page back"
        );
    }

    fn backfill_test_page(ws: WorkspaceId, proj: ProjectId, sid: SessionId) -> NewPage {
        NewPage {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new(format!("sessions/{sid}.md")).unwrap(),
            title: "Backfill fixture".into(),
            body: "Fixture work distilled into a durable summary.".into(),
            tier: ai_memory_core::Tier::Episodic,
            frontmatter_json: serde_json::json!({"session_id": sid.to_string()}),
            pinned: false,
            links: vec![],
            author_id: None,
            expires_at: None,
            entities: vec![],
            evidence: vec![],
            trust_class: Some(ai_memory_core::TrustClass::ModelGenerated),
        }
    }

    /// A session closed by the sweep returns to the auto-improvement queue
    /// when a real `SessionEnd` with new observations re-ends it: the end
    /// stamp deletes the sweep's parked claim in the same transaction.
    #[tokio::test]
    async fn abandoned_sweep_closed_session_returns_to_candidates_after_real_reend() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "abandoned-sweep", None)
            .await
            .unwrap();
        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();

        let now = jiff::Timestamp::now().as_microsecond();
        let one_hour_us = 3_600 * 1_000_000;
        let swept = aged_open_session(&store, ws, proj, now - 49 * one_hour_us, 4).await;
        let closed = store
            .writer
            .close_abandoned_sessions(now - 48 * one_hour_us)
            .await
            .unwrap();
        assert_eq!(closed, 1);
        let candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert!(
            candidates.iter().all(|c| c.session_id != swept),
            "the parked claim must exclude the sweep-closed session"
        );

        // New work, then the real end stamp.
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id: swept,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "resumed work".into(),
                    body: "more durable work".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
        store.writer.end_session(swept, None).await.unwrap();

        assert!(
            auto_improve_claim_row(&store, swept).is_none(),
            "the real end must delete the sweep's parked claim"
        );
        let candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].session_id, swept);
    }

    /// A `SessionEnd` with no new observation answers `AlreadyEnded` before
    /// `end_session_row` runs, so a sweep-closed session stays parked: the
    /// claim keeps its marker and the session stays out of the queue. That is
    /// the accepted limit — the work the sweep closed was never reviewed.
    #[tokio::test]
    async fn abandoned_sweep_closed_session_stays_parked_without_new_work() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "abandoned-sweep", None)
            .await
            .unwrap();
        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();

        let now = jiff::Timestamp::now().as_microsecond();
        let one_hour_us = 3_600 * 1_000_000;
        let swept = aged_open_session(&store, ws, proj, now - 49 * one_hour_us, 2).await;
        let closed = store
            .writer
            .close_abandoned_sessions(now - 48 * one_hour_us)
            .await
            .unwrap();
        assert_eq!(closed, 1);

        let disposition = store
            .reader
            .session_end_disposition(swept, ws, proj, AgentKind::OpenCode)
            .await
            .unwrap();
        assert_eq!(
            disposition,
            SessionEndDisposition::AlreadyEnded,
            "without new observations the real end never reaches the end stamp"
        );

        let (last_error, attempts, last_failed_at) =
            auto_improve_claim_row(&store, swept).expect("the claim must stay parked");
        assert_eq!(last_error.as_deref(), Some(ABANDONED_SWEEP_CLAIM_ERROR));
        assert_eq!(attempts, AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS);
        assert!(last_failed_at.is_some());

        let candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert!(candidates.iter().all(|c| c.session_id != swept));
    }

    /// A claim parked by a genuine review failure survives a real
    /// `SessionEnd` with its `last_error` and `attempts` intact: only the
    /// sweep's marker error un-parks a claim.
    #[tokio::test]
    async fn real_session_end_keeps_a_parked_claim_from_a_real_failure() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "abandoned-sweep", None)
            .await
            .unwrap();
        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();

        let session = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::OpenCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store.writer.end_session(session, None).await.unwrap();
        let conn = Connection::open(store.db_path()).unwrap();
        let ended_at: i64 = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![session.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();

        let error = "auto-improve failed: class=provider status=400";
        let mut attempts = 0;
        for _ in 0..AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS {
            assert!(
                store
                    .writer
                    .claim_auto_improve_scheduler_session(ws, proj, session, ended_at)
                    .await
                    .unwrap(),
                "the claim must succeed for a real end past the watermark"
            );
            attempts = store
                .writer
                .record_auto_improve_claim_failure(ws, proj, session, error)
                .await
                .unwrap();
        }
        assert_eq!(attempts, AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS);

        // A real end of the resumed session.
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id: session,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "resumed work".into(),
                    body: "more durable work".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
        store.writer.end_session(session, None).await.unwrap();

        let (last_error, attempts, last_failed_at) =
            auto_improve_claim_row(&store, session).expect("the claim must survive");
        assert_eq!(last_error.as_deref(), Some(error));
        assert_eq!(attempts, AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS);
        assert!(last_failed_at.is_some());

        let candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert!(
            candidates.is_empty(),
            "a parked claim still excludes the session"
        );
    }

    /// The sweep never overwrites an existing claim: `ON CONFLICT(session_id)
    /// DO NOTHING` leaves a claim the scheduler wrote exactly as it is.
    #[tokio::test]
    async fn abandoned_sweep_keeps_an_existing_claim_untouched() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "abandoned-sweep", None)
            .await
            .unwrap();
        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();

        let now = jiff::Timestamp::now().as_microsecond();
        let one_hour_us = 3_600 * 1_000_000;
        let session = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::OpenCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store.writer.end_session(session, None).await.unwrap();
        let conn = Connection::open(store.db_path()).unwrap();
        let ended_at: i64 = conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![session.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();

        assert!(
            store
                .writer
                .claim_auto_improve_scheduler_session(ws, proj, session, ended_at)
                .await
                .unwrap()
        );
        let attempts = store
            .writer
            .record_auto_improve_claim_failure(
                ws,
                proj,
                session,
                "auto-improve failed: class=provider status=500",
            )
            .await
            .unwrap();
        assert_eq!(attempts, 1);
        let before = auto_improve_claim_row(&store, session).expect("the claim must exist");

        // A resuming harness (Grok/Kimi reuse the session id after an end)
        // reopens the session, which then goes stale again.
        conn.execute(
            "UPDATE sessions SET ended_at = NULL, started_at = ?1 WHERE id = ?2",
            params![now - 49 * one_hour_us, session.as_bytes()],
        )
        .unwrap();

        let closed = store
            .writer
            .close_abandoned_sessions(now - 48 * one_hour_us)
            .await
            .unwrap();
        assert_eq!(closed, 1);

        assert_eq!(
            auto_improve_claim_row(&store, session),
            Some(before),
            "the sweep must not touch an existing claim"
        );
    }

    /// `experience_pass_due` does not count a session the sweep parked — the
    /// sweep closed it, not a real `SessionEnd` — while a session ended by a
    /// real `SessionEnd` still counts.
    #[tokio::test]
    async fn experience_pass_excludes_sessions_parked_by_the_sweep() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "abandoned-sweep", None)
            .await
            .unwrap();
        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();

        let now = jiff::Timestamp::now().as_microsecond();
        let one_hour_us = 3_600 * 1_000_000;
        // Move the experience anchor 50h back: only then can a session whose
        // last activity is 49h ago be "newer than the last pass" at all.
        let conn = Connection::open(store.db_path()).unwrap();
        conn.execute(
            "UPDATE auto_improve_scheduler_state \
             SET last_experience_run_at = ?1 \
             WHERE workspace_id = ?2 AND project_id = ?3",
            params![now - 50 * one_hour_us, ws.as_bytes(), proj.as_bytes()],
        )
        .unwrap();

        let swept = aged_open_session(&store, ws, proj, now - 49 * one_hour_us, 2).await;
        let control = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: control,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::OpenCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store.writer.end_session(control, None).await.unwrap();

        let closed = store
            .writer
            .close_abandoned_sessions(now - 48 * one_hour_us)
            .await
            .unwrap();
        assert_eq!(closed, 1);
        assert!(
            auto_improve_claim_row(&store, swept).is_some(),
            "the sweep must park a claim for the closed session"
        );

        let (count, anchor) = store.reader.experience_pass_due(ws, proj).await.unwrap();
        assert_eq!(anchor, now - 50 * one_hour_us);
        assert_eq!(
            count, 1,
            "only the real-SessionEnd session counts; the sweep-parked one is excluded"
        );
    }

    // #833: a claim is the scheduler's in-flight marker, but the only writer was
    // `INSERT OR IGNORE` — nothing ever removed or expired a row. A review that
    // failed left the claim behind with no `auto_improve_runs` row, and the
    // candidate query excludes on the claim alone, so the session was dropped
    // from every future tick with no operator-visible state.
    #[tokio::test]
    async fn auto_improve_failed_claim_is_retried_then_parked() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        let session = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::OpenCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store.writer.end_session(session, None).await.unwrap();

        let candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 1);

        // Every attempt but the last releases the session back to the queue.
        for attempt in 1..AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS {
            let candidates = store
                .reader
                .auto_improve_candidate_sessions(ws, proj, 0, 10)
                .await
                .unwrap();
            assert_eq!(
                candidates.len(),
                1,
                "session should still be a candidate before attempt {attempt}"
            );
            assert!(
                store
                    .writer
                    .claim_auto_improve_scheduler_session(
                        ws,
                        proj,
                        candidates[0].session_id,
                        candidates[0].ended_at,
                    )
                    .await
                    .unwrap()
            );
            // In flight: not a candidate while the review is running.
            assert!(
                store
                    .reader
                    .auto_improve_candidate_sessions(ws, proj, 0, 10)
                    .await
                    .unwrap()
                    .is_empty(),
                "an in-flight claim must not be handed out twice"
            );
            let attempts = store
                .writer
                .record_auto_improve_claim_failure(
                    ws,
                    proj,
                    session,
                    "error decoding response body",
                )
                .await
                .unwrap();
            assert_eq!(attempts, attempt);
        }

        // The final failure parks the session instead of looping forever.
        let candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 1);
        store
            .writer
            .claim_auto_improve_scheduler_session(ws, proj, session, candidates[0].ended_at)
            .await
            .unwrap();
        let attempts = store
            .writer
            .record_auto_improve_claim_failure(
                ws,
                proj,
                session,
                "create proposal target already exists",
            )
            .await
            .unwrap();
        assert_eq!(attempts, AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS);
        assert!(
            store
                .reader
                .auto_improve_candidate_sessions(ws, proj, 0, 10)
                .await
                .unwrap()
                .is_empty(),
            "an exhausted claim stays parked rather than spinning every tick"
        );

        // ...and it is visible, which a bare claim never was.
        let parked = store
            .reader
            .auto_improve_parked_claims(ws, proj)
            .await
            .unwrap();
        assert_eq!(parked.len(), 1);
        assert_eq!(parked[0].session_id, session);
        assert_eq!(parked[0].attempts, AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS);
        assert_eq!(
            parked[0].last_error.as_deref(),
            Some("create proposal target already exists")
        );
    }

    #[tokio::test]
    async fn auto_improve_park_interrupted_claims_only_parks_orphaned_inflight_claims() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(1)).await;

        let make_ended_session = || async {
            let sid = SessionId::new();
            store
                .writer
                .begin_session(NewSession {
                    occurred_at: None,
                    id: sid,
                    workspace_id: ws,
                    project_id: proj,
                    agent_kind: AgentKind::OpenCode,
                    cwd: None,
                    actor_user: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
            store.writer.end_session(sid, None).await.unwrap();
            sid
        };

        // (a) Orphaned in-flight claim: claimed, no run row, last_failed_at IS NULL.
        let orphaned_sid = make_ended_session().await;
        // (b) Completed claim: claimed, matching auto_improve_runs row, last_failed_at IS NULL.
        let completed_sid = make_ended_session().await;
        // (c) Retryable failed claim: claimed then failed once (attempts = 1, last_failed_at IS NOT NULL).
        let retryable_sid = make_ended_session().await;

        let candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 3);
        for candidate in &candidates {
            assert!(
                store
                    .writer
                    .claim_auto_improve_scheduler_session(
                        ws,
                        proj,
                        candidate.session_id,
                        candidate.ended_at,
                    )
                    .await
                    .unwrap()
            );
        }

        // Record a completed review run for (b).
        let mut completed_run = stage_input(ws, proj, Vec::new());
        completed_run.session_id = Some(completed_sid);
        store
            .writer
            .stage_auto_improve_run(completed_run)
            .await
            .unwrap();

        // Record one retryable failure for (c).
        let retryable_attempts = store
            .writer
            .record_auto_improve_claim_failure(ws, proj, retryable_sid, "transient timeout")
            .await
            .unwrap();
        assert_eq!(retryable_attempts, 1);

        // Before startup recovery, (a) is hidden from both candidates and parked claims.
        assert!(
            store
                .reader
                .auto_improve_parked_claims(ws, proj)
                .await
                .unwrap()
                .is_empty()
        );

        let now = jiff::Timestamp::from_microsecond(1_700_000_000_000_000).unwrap();
        let parked_now = store
            .writer
            .park_interrupted_auto_improve_claims(now)
            .await
            .unwrap();
        assert_eq!(
            parked_now,
            vec![InterruptedAutoImproveClaim {
                workspace_id: ws,
                project_id: proj,
                session_id: orphaned_sid,
            }]
        );

        // Only (a) is surfaced in auto_improve_parked_claims with the interrupted error.
        let parked = store
            .reader
            .auto_improve_parked_claims(ws, proj)
            .await
            .unwrap();
        assert_eq!(parked.len(), 1);
        assert_eq!(parked[0].session_id, orphaned_sid);
        assert_eq!(parked[0].attempts, AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS);
        assert_eq!(
            parked[0].last_error.as_deref(),
            Some(INTERRUPTED_REVIEW_CLAIM_ERROR)
        );
        assert_eq!(parked[0].last_failed_at, Some(now.as_microsecond()));

        // (c) remains a retryable candidate; (a) and (b) are not candidates.
        let remaining_candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert_eq!(remaining_candidates.len(), 1);
        assert_eq!(remaining_candidates[0].session_id, retryable_sid);

        // Second call is idempotent and returns no rows.
        let parked_again = store
            .writer
            .park_interrupted_auto_improve_claims(
                jiff::Timestamp::from_microsecond(1_700_000_005_000_000).unwrap(),
            )
            .await
            .unwrap();
        assert!(parked_again.is_empty());
        // Timestamp on (a) was not overwritten by the idempotent second call.
        let parked_after = store
            .reader
            .auto_improve_parked_claims(ws, proj)
            .await
            .unwrap();
        assert_eq!(parked_after.len(), 1);
        assert_eq!(parked_after[0].last_failed_at, Some(now.as_microsecond()));
    }

    #[tokio::test]
    async fn auto_improve_scheduler_claim_is_unique_across_store_instances() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();
        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;

        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::OpenCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store.writer.end_session(session_id, None).await.unwrap();
        let ended_at = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 1)
            .await
            .unwrap()[0]
            .ended_at;

        let second_store = Store::open(tmp.path()).unwrap();
        let (first, second) = tokio::join!(
            store
                .writer
                .claim_auto_improve_scheduler_session(ws, proj, session_id, ended_at),
            second_store
                .writer
                .claim_auto_improve_scheduler_session(ws, proj, session_id, ended_at),
        );
        let claimed = [first.unwrap(), second.unwrap()];
        assert_eq!(claimed.into_iter().filter(|claimed| *claimed).count(), 1);

        let conn = Connection::open(store.db_path()).unwrap();
        let claim_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM auto_improve_scheduler_claims WHERE session_id = ?1",
                params![session_id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(claim_rows, 1);
    }

    #[tokio::test]
    async fn v103_schema_upgrades_to_current_without_backlog_or_integrity_breaks() {
        let tmp = TempDir::new().unwrap();
        let db_dir = tmp.path().join("db");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_path = db_dir.join(DB_FILENAME);

        let session_id = SessionId::new();
        {
            let mut conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
            super::migrations::run_to(&mut conn, 19).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();

            let ws = super::ops::get_or_create_workspace(&mut conn, "default").unwrap();
            let proj =
                super::ops::get_or_create_project(&mut conn, &ws, "ai-memory", None).unwrap();
            // Raw-SQL seeding: the v19-era schema predates the V36
            // `expires_at` column that current `upsert_page` writes.
            let page_id = super::ops::tests::insert_page_pre_v36(
                &conn,
                &sample_page(ws, proj, "notes/v103.md", "v1.0.3 upgrade fixture"),
            );
            // Era-appropriate raw insert: this fixture stops at V19 on
            // purpose, while `begin_session` writes whatever columns the
            // CURRENT schema has — including V40's `actor_user`, which a
            // v19-era `sessions` table does not have.
            conn.execute(
                "INSERT INTO sessions \
                 (id, workspace_id, project_id, agent_kind, cwd, started_at) \
                 VALUES (?1, ?2, ?3, 'open-code', NULL, ?4)",
                params![
                    session_id.as_bytes(),
                    ws.as_bytes(),
                    proj.as_bytes(),
                    jiff::Timestamp::now().as_microsecond(),
                ],
            )
            .unwrap();
            super::ops::insert_observation(
                &mut conn,
                &NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "prompt".into(),
                    body: "upgrade observation survives".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
            )
            .unwrap();
            conn.execute(
                "UPDATE sessions SET ended_at = 1, summary_page_id = ?1 WHERE id = ?2",
                params![page_id.as_bytes(), session_id.as_bytes()],
            )
            .unwrap();
        }

        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "ai-memory", None)
            .await
            .unwrap();

        assert_eq!(
            store
                .reader
                .latest_completed_session_for_project(ws, proj)
                .await
                .unwrap(),
            Some(session_id)
        );
        assert_eq!(
            store
                .reader
                .search_observations_for_project(ws, proj, "upgrade".into(), 10)
                .await
                .unwrap()
                .len(),
            1
        );
        let page = store
            .reader
            .page_body_by_ids(ws, proj, "notes/v103.md")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(page.body, "v1.0.3 upgrade fixture");

        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();
        assert!(
            store
                .reader
                .auto_improve_candidate_sessions(ws, proj, 0, 10)
                .await
                .unwrap()
                .is_empty(),
            "v1.0.3-era completed sessions must become the first-run watermark, not backlog"
        );

        let conn = Connection::open(store.db_path()).unwrap();
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        let fk_violations: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(fk_violations, 0);
        for table in [
            "auto_improve_runs",
            "auto_improve_proposals",
            "auto_improve_proposal_events",
            "auto_improve_scheduler_state",
            "auto_improve_scheduler_claims",
        ] {
            let exists: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    params![table],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(exists, 1, "{table} should exist after v1.0.3 upgrade");
        }
    }

    #[tokio::test]
    async fn list_projects_with_stats_returns_aggregates() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "my-project", None)
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "a.md", "alpha"))
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "b.md", "beta"))
            .await
            .unwrap();

        let summaries = store.reader.list_projects_with_stats(None).await.unwrap();
        assert_eq!(summaries.len(), 1);
        let s = &summaries[0];
        assert_eq!(s.workspace_name, "default");
        assert_eq!(s.project_name, "my-project");
        assert_eq!(s.page_count, 2);
        assert!(s.last_updated.is_some());
    }

    #[tokio::test]
    async fn list_projects_and_workspaces_with_stats_hide_expired_pages() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let mixed = store
            .writer
            .get_or_create_project(ws, "mixed", None)
            .await
            .unwrap();
        let expired_only = store
            .writer
            .get_or_create_project(ws, "expired-only", None)
            .await
            .unwrap();

        let now = jiff::Timestamp::now().as_second();
        let at = |seconds: i64| Some(jiff::Timestamp::from_second(seconds).unwrap());

        for (path, expires_at) in [
            ("expired.md", at(now - 60)),
            ("future.md", at(now + 3_600)),
            ("live.md", None),
        ] {
            let mut page = sample_page(ws, mixed, path, "body");
            page.expires_at = expires_at;
            store.writer.upsert_page(page).await.unwrap();
        }

        let mut only = sample_page(ws, expired_only, "stale.md", "stale body");
        only.expires_at = at(now - 120);
        store.writer.upsert_page(only).await.unwrap();

        // Project summaries omit the expired pages from page_count and last_updated.
        let summaries = store.reader.list_projects_with_stats(None).await.unwrap();
        assert_eq!(summaries.len(), 2);

        let mixed_summary = summaries
            .iter()
            .find(|s| s.project_name == "mixed")
            .expect("mixed project summary");
        assert_eq!(mixed_summary.page_count, 2);
        assert!(mixed_summary.last_updated.is_some());

        let expired_summary = summaries
            .iter()
            .find(|s| s.project_name == "expired-only")
            .expect("expired-only project summary");
        assert_eq!(expired_summary.page_count, 0);
        assert_eq!(expired_summary.last_updated, None);

        // Filtered by workspace matches.
        let ws_projects = store
            .reader
            .list_projects_with_stats_for_workspace("default".to_string(), None)
            .await
            .unwrap();
        assert_eq!(ws_projects.len(), 2);

        // Workspace aggregates count only unexpired pages across projects.
        let ws_summaries = store.reader.list_workspaces_with_stats(None).await.unwrap();
        assert_eq!(ws_summaries.len(), 1);
        assert_eq!(ws_summaries[0].workspace_name, "default");
        assert_eq!(ws_summaries[0].project_count, 2);
        assert_eq!(ws_summaries[0].page_count, 2);
        assert!(ws_summaries[0].last_updated.is_some());
    }

    /// #1208: a project id is an address, so it must be exposed exactly where
    /// the name is -- no wider. Boundary row 9's rule is that a restricted
    /// project is hidden from a caller without a grant, and this pins that the
    /// new id column inherits that rule rather than bypassing it. The filter is
    /// on the row, so a restricted row is absent entirely; the control proves
    /// the id IS returned once the caller may see the row, so a blanket deny
    /// would not pass for a working guard.
    #[tokio::test]
    async fn list_projects_with_stats_hides_a_restricted_projects_id_from_an_ungranted_viewer() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let open = store
            .writer
            .get_or_create_project(ws, "open-project", None)
            .await
            .unwrap();
        let secret = store
            .writer
            .get_or_create_project(ws, "secret-project", None)
            .await
            .unwrap();
        store
            .writer
            .set_access_mode(secret, crate::AccessMode::Restricted)
            .await
            .unwrap();

        let outsider = ai_memory_core::UserId::new();

        // Adversarial: the ungranted viewer sees neither the restricted
        // project's name NOR its id -- the id must not be a side channel
        // around the name-hiding rule.
        let visible = store
            .reader
            .list_projects_with_stats(Some(outsider))
            .await
            .unwrap();
        assert!(
            visible.iter().any(|s| s.project_name == "open-project"),
            "the open project (and its id) must still be listed: {visible:?}"
        );
        assert_eq!(
            visible
                .iter()
                .filter(|s| s.project_id == secret.to_string())
                .count(),
            0,
            "a restricted project's id must not leak to an ungranted viewer: {visible:?}"
        );
        assert_eq!(
            visible
                .iter()
                .filter(|s| s.project_name == "secret-project")
                .count(),
            0,
            "and neither may its name: {visible:?}"
        );
        assert_eq!(
            visible
                .iter()
                .find(|s| s.project_name == "open-project")
                .map(|s| s.project_id.as_str()),
            Some(open.to_string().as_str()),
            "the visible row still carries its own id: {visible:?}"
        );

        // Control: the operator (no viewer filter) sees both, ids included.
        let all = store.reader.list_projects_with_stats(None).await.unwrap();
        assert_eq!(all.len(), 2, "the operator surface lists both: {all:?}");
        assert!(
            all.iter().any(|s| s.project_id == secret.to_string()),
            "the operator may see the restricted id: {all:?}"
        );
    }

    #[tokio::test]
    async fn list_pages_returns_latest_pages_for_project() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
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
        store
            .writer
            .upsert_page(sample_page(ws, proj, "x.md", "body x"))
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "y.md", "body y"))
            .await
            .unwrap();
        // Supersede x.md — should still appear once (latest version).
        store
            .writer
            .upsert_page(sample_page(ws, proj, "x.md", "body x updated"))
            .await
            .unwrap();

        let pages = store.reader.list_pages("default", "scratch").await.unwrap();
        assert_eq!(pages.len(), 2, "only is_latest=1 pages");
        let paths: Vec<&str> = pages.iter().map(|p| p.path.as_str()).collect();
        assert!(paths.contains(&"x.md"));
        assert!(paths.contains(&"y.md"));
    }

    #[tokio::test]
    async fn reader_list_unexpired_pages_hides_only_the_expired_ones() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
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
        let now = jiff::Timestamp::now().as_second();
        let at = |seconds: i64| Some(jiff::Timestamp::from_second(seconds).unwrap());
        for (path, expires_at) in [
            ("expired.md", at(now - 60)),
            ("future.md", at(now + 3_600)),
            ("live.md", None),
        ] {
            let mut page = sample_page(ws, proj, path, "body");
            page.expires_at = expires_at;
            store.writer.upsert_page(page).await.unwrap();
        }

        let paths = |pages: Vec<PageSummary>| -> Vec<String> {
            pages.into_iter().map(|p| p.path).collect()
        };
        // The full listing keeps the expired page for the callers that
        // copy or audit every current page.
        assert_eq!(
            paths(store.reader.list_pages("default", "scratch").await.unwrap()),
            ["expired.md", "future.md", "live.md"]
        );
        // The reader-facing listing drops it, and only it: a TTL still
        // ahead and no TTL at all both stay.
        assert_eq!(
            paths(
                store
                    .reader
                    .list_unexpired_pages("default", "scratch")
                    .await
                    .unwrap()
            ),
            ["future.md", "live.md"]
        );
    }

    /// Namespace reads stay in scope, hide expired pages, and treat
    /// wildcard characters in directory names as ordinary path characters.
    #[tokio::test]
    async fn namespace_reads_are_scoped_ttl_aware_and_literal() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let scratch = store
            .writer
            .get_or_create_project(ws, "scratch", None)
            .await
            .unwrap();
        let other = store
            .writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();
        let elsewhere = store
            .writer
            .get_or_create_workspace("elsewhere")
            .await
            .unwrap();
        let elsewhere_scratch = store
            .writer
            .get_or_create_project(elsewhere, "scratch", None)
            .await
            .unwrap();
        let now = jiff::Timestamp::now().as_second();
        for (workspace, project, path) in [
            (ws, scratch, "notes/a.md"),
            (ws, scratch, "notes/nested/report.md"),
            (ws, scratch, "notes_deep/b.md"),
            (ws, scratch, "notesX2026/z.md"),
            (ws, scratch, "Notes/case.md"),
            (ws, scratch, "notes0/sibling.md"),
            (ws, scratch, "café_%/literal.md"),
            (ws, scratch, "caféXY/sibling.md"),
            (ws, other, "sibling/c.md"),
            (ws, other, "notes/sibling-project.md"),
            (elsewhere, elsewhere_scratch, "solo/d.md"),
            (elsewhere, elsewhere_scratch, "notes/sibling-workspace.md"),
        ] {
            store
                .writer
                .upsert_page(sample_page(workspace, project, path, "body"))
                .await
                .unwrap();
        }
        let mut expired = sample_page(ws, scratch, "stale/e.md", "body");
        expired.expires_at = Some(jiff::Timestamp::from_second(now - 60).unwrap());
        store.writer.upsert_page(expired).await.unwrap();
        let mut expired = sample_page(ws, scratch, "notes/expired.md", "body");
        expired.expires_at = Some(jiff::Timestamp::from_second(now - 60).unwrap());
        store.writer.upsert_page(expired).await.unwrap();

        let list = |namespace: &'static str| {
            store
                .reader
                .list_unexpired_namespace_pages("default", "scratch", namespace)
        };
        let paths =
            |rows: Vec<PageSummary>| rows.into_iter().map(|row| row.path).collect::<Vec<_>>();
        assert_eq!(
            paths(list("notes").await.unwrap()),
            ["notes/a.md", "notes/nested/report.md"]
        );
        assert_eq!(paths(list("café_%").await.unwrap()), ["café_%/literal.md"]);
        // A sibling namespace answers for itself, not for `notes`.
        assert_eq!(
            paths(list("notes_deep").await.unwrap()),
            ["notes_deep/b.md"]
        );
        // `_` would be a LIKE wildcard; the range read treats it literally, so
        // `notes_2026` does not match `notesX2026/z.md`.
        assert!(list("notes_2026").await.unwrap().is_empty());
        // The owning project still sees its namespace.
        assert_eq!(
            paths(
                store
                    .reader
                    .list_unexpired_namespace_pages("default", "other", "sibling")
                    .await
                    .unwrap()
            ),
            ["sibling/c.md"]
        );
        for empty in ["missing", "stale", "sibling", "solo"] {
            assert!(list(empty).await.unwrap().is_empty(), "{empty}");
        }
    }

    #[tokio::test]
    async fn reader_page_kinds_follow_canonical_paths_across_surfaces() {
        const CASES: [(&str, &str); 9] = [
            ("_rules/rule.md", "rule"),
            ("_slots/focus.md", "slot"),
            ("sessions/session.md", "session"),
            ("decisions/decision.md", "decision"),
            ("gotchas/gotcha.md", "gotcha"),
            ("concepts/concept.md", "concept"),
            ("procedures/procedure.md", "procedure"),
            ("notes/note.md", "note"),
            ("misc/fallback.md", "fact"),
        ];

        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "kind-test", None)
            .await
            .unwrap();

        let mut session_id = None;
        for (path, _) in CASES {
            let id = store
                .writer
                .upsert_page(sample_page(ws, proj, path, "body"))
                .await
                .unwrap();
            if path == "sessions/session.md" {
                session_id = Some(id);
            }
        }

        let mut override_page = sample_page(ws, proj, "sessions/override.md", "override");
        override_page.frontmatter_json = serde_json::json!({"kind": "note"});
        store.writer.upsert_page(override_page).await.unwrap();

        let mut source = sample_page(ws, proj, "notes/source.md", "linked source");
        source.links = vec![PagePath::new("sessions/session.md").unwrap().into()];
        store.writer.upsert_page(source).await.unwrap();

        let assert_briefing_kinds = |pages: &[BriefingPage]| {
            for (path, expected) in CASES {
                let page = pages.iter().find(|page| page.path == path).unwrap();
                assert_eq!(page.kind, expected, "wrong briefing kind for {path}");
            }
            let override_page = pages
                .iter()
                .find(|page| page.path == "sessions/override.md")
                .unwrap();
            assert_eq!(override_page.kind, "note", "explicit kind must win");
        };

        let listed = store
            .reader
            .list_pages("default", "kind-test")
            .await
            .unwrap();
        for (path, expected) in CASES {
            let page = listed.iter().find(|page| page.path == path).unwrap();
            assert_eq!(page.kind, expected, "wrong list kind for {path}");
        }
        assert_eq!(
            listed
                .iter()
                .find(|page| page.path == "sessions/override.md")
                .unwrap()
                .kind,
            "note",
            "explicit kind must win"
        );

        assert_briefing_kinds(
            &store
                .reader
                .briefing(100, ai_memory_core::OwnerFilter::Any)
                .await
                .unwrap()
                .recent_pages,
        );
        assert_briefing_kinds(
            &store
                .reader
                .briefing_for_workspace(ws, 100, ai_memory_core::OwnerFilter::Any, None)
                .await
                .unwrap()
                .recent_pages,
        );
        let project_briefing = store
            .reader
            .briefing_for_project(ws, proj, 100, ai_memory_core::OwnerFilter::Any, false)
            .await
            .unwrap();
        assert_briefing_kinds(&project_briefing.recent_pages);
        assert_eq!(project_briefing.rules[0].kind, "rule");
        assert_eq!(project_briefing.slots[0].kind, "slot");
        let (_, session_recent) = store
            .reader
            .session_brief_pages(ws, proj, 100, 100)
            .await
            .unwrap();
        assert_briefing_kinds(&session_recent);

        let session_id = session_id.unwrap();
        assert_eq!(
            store
                .reader
                .page_meta("default", "kind-test", "sessions/session.md")
                .await
                .unwrap()
                .unwrap()
                .kind,
            "session"
        );
        assert_eq!(
            store
                .reader
                .page_meta_by_id(session_id, None)
                .await
                .unwrap()
                .unwrap()
                .kind,
            "session"
        );
        assert_eq!(
            store
                .reader
                .page_meta_by_path("concepts/concept.md", None)
                .await
                .unwrap()
                .unwrap()
                .kind,
            "concept"
        );

        let source_links = store
            .reader
            .page_links(ws, proj, "notes/source.md".into(), None)
            .await
            .unwrap();
        assert_eq!(source_links.links[0].kind, "session");
        let target_links = store
            .reader
            .page_links(ws, proj, "sessions/session.md".into(), None)
            .await
            .unwrap();
        assert_eq!(target_links.backlinks[0].kind, "note");

        let health = store
            .reader
            .health_detail_for_project(ws, proj, 100)
            .await
            .unwrap();
        assert_eq!(
            health
                .orphans
                .iter()
                .find(|page| page.path == "procedures/procedure.md")
                .unwrap()
                .kind,
            "procedure"
        );
    }

    /// P4 (docs/design-hindsight-borrowings.md §5): `settled_first` is
    /// opt-in and additive. `false` (the default) leaves `settled` empty
    /// and every other field of the snapshot untouched; `true` populates
    /// it with the project's `rule`/`decision` pages, ordered by evidence
    /// count then recency, and excludes every other kind.
    #[tokio::test]
    async fn briefing_settled_first_orders_by_evidence_then_recency() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "settled-test", None)
            .await
            .unwrap();

        let mut decision_a = sample_page(ws, proj, "decisions/decision-a.md", "body a");
        decision_a.evidence = vec![
            PageEvidence {
                kind: PageEvidenceKind::Session,
                source_id: "session-1".into(),
                observations: Default::default(),
            },
            PageEvidence {
                kind: PageEvidenceKind::Session,
                source_id: "session-2".into(),
                observations: Default::default(),
            },
        ];
        store.writer.upsert_page(decision_a).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;

        store
            .writer
            .upsert_page(sample_page(ws, proj, "_rules/rule-a.md", "body rule"))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;

        // Written last (and with zero evidence), so among the two
        // zero-evidence pages this one must sort first on recency.
        store
            .writer
            .upsert_page(sample_page(ws, proj, "decisions/decision-b.md", "body b"))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;

        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/plain-note.md", "body note"))
            .await
            .unwrap();

        let unchanged = store
            .reader
            .briefing_for_project(ws, proj, 10, ai_memory_core::OwnerFilter::Any, false)
            .await
            .unwrap();
        assert!(
            unchanged.settled.is_empty(),
            "settled_first=false must leave settled empty"
        );
        assert_eq!(unchanged.recent_pages.len(), 4);

        let settled_first = store
            .reader
            .briefing_for_project(ws, proj, 10, ai_memory_core::OwnerFilter::Any, true)
            .await
            .unwrap();
        let settled_paths: Vec<&str> = settled_first
            .settled
            .iter()
            .map(|p| p.path.as_str())
            .collect();
        assert_eq!(
            settled_paths,
            vec![
                "decisions/decision-a.md",
                "decisions/decision-b.md",
                "_rules/rule-a.md",
            ],
            "expected evidence-count-then-recency order: {settled_paths:?}"
        );
        assert!(
            !settled_paths.contains(&"notes/plain-note.md"),
            "a plain note must not appear in settled"
        );
        assert_eq!(settled_first.settled[0].evidence_count, 2);
        assert_eq!(settled_first.settled[1].evidence_count, 0);
        assert_eq!(settled_first.settled[2].evidence_count, 0);
        assert_eq!(settled_first.settled[0].kind, "decision");
        assert_eq!(settled_first.settled[2].kind, "rule");
        // Every other field is identical to the settled_first=false snapshot.
        assert_eq!(
            settled_first.recent_pages.len(),
            unchanged.recent_pages.len()
        );
        assert_eq!(
            settled_first.counts.pages_latest,
            unchanged.counts.pages_latest
        );
    }

    #[tokio::test]
    async fn page_meta_returns_metadata_for_existing_page() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "meta-test", None)
            .await
            .unwrap();
        let page = NewPage {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new("decisions/d1.md").unwrap(),
            title: "Decision One".into(),
            body: "content here".into(),
            tier: Tier::Semantic,
            frontmatter_json: serde_json::json!({"kind": "decision"}),
            pinned: true,
            links: Vec::new(),
            author_id: None,
            expires_at: None,
            entities: Vec::new(),
            evidence: Vec::new(),
            trust_class: None,
        };
        store.writer.upsert_page(page).await.unwrap();

        let meta = store
            .reader
            .page_meta("default", "meta-test", "decisions/d1.md")
            .await
            .unwrap();
        let meta = meta.expect("page_meta should return Some for existing page");
        assert_eq!(meta.workspace_name, "default");
        assert_eq!(meta.project_name, "meta-test");
        assert_eq!(meta.path, "decisions/d1.md");
        assert_eq!(meta.title, "Decision One");
        assert_eq!(meta.kind, "decision");
        assert!(meta.pinned);

        // Non-existent page returns None.
        let none = store
            .reader
            .page_meta("default", "meta-test", "no-such.md")
            .await
            .unwrap();
        assert!(none.is_none());
    }

    #[tokio::test]
    async fn delete_stale_page_embeddings_removes_mismatched_rows() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "test", None)
            .await
            .unwrap();
        let p1 = store
            .writer
            .upsert_page(sample_page(ws, proj, "a.md", "body a"))
            .await
            .unwrap();
        let p2 = store
            .writer
            .upsert_page(sample_page(ws, proj, "b.md", "body b"))
            .await
            .unwrap();
        store
            .writer
            .store_embedding(
                p1,
                vec![0u8; 4],
                "google".into(),
                "models/gemini-embedding-001".into(),
                768,
            )
            .await
            .unwrap();
        store
            .writer
            .store_embedding(
                p2,
                vec![1u8; 4],
                "openai".into(),
                "openai/text-embedding-3-small".into(),
                1536,
            )
            .await
            .unwrap();
        let n = store
            .writer
            .delete_stale_page_embeddings(
                ws,
                Some(proj),
                "openai".into(),
                "openai/text-embedding-3-small".into(),
                1536,
            )
            .await
            .unwrap();
        assert_eq!(n, 1);
        let mismatch = store
            .reader
            .embedding_meta_for_mismatch(
                "openai".into(),
                "openai/text-embedding-3-small".into(),
                1536,
            )
            .await
            .unwrap();
        assert!(mismatch.is_empty());
    }

    /// A run starts with the workstream's current session, which is no
    /// evidence that its child used it; a link during the run is, even one
    /// that repeats that session. A link refused after the context packet
    /// went out marks nothing, and a finish that names another session drops
    /// the mark, which belonged to the one before.
    #[tokio::test]
    async fn managed_run_status_reports_a_link_made_during_the_run() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(ws, "managed", None)
            .await
            .unwrap();
        let prepare = PrepareWorkstreamRun {
            scope_by_id: false,
            workspace_id: ws,
            project_id: project,
            repo_fingerprint: "repo".into(),
            worktree_fingerprint: "worktree".into(),
            cwd: "/repo".into(),
            agent: AgentKind::Codex,
            automatic_harness: false,
            available_agents: Vec::new(),
            selection: WorkstreamSelection::Current,
            lease_owner: "test:1".into(),
        };
        let status = async |run_id| {
            let status = store
                .reader
                .managed_run_status(run_id)
                .await
                .unwrap()
                .unwrap();
            (status.native_session_id, status.native_session_linked)
        };

        let first = store
            .writer
            .prepare_workstream_run(prepare.clone())
            .await
            .unwrap();
        assert_eq!(status(first.run_id).await, (None, false));
        assert!(
            store
                .writer
                .link_managed_run_session(first.run_id, AgentKind::Codex, "native-1")
                .await
                .unwrap()
        );
        assert_eq!(status(first.run_id).await, (Some("native-1".into()), true));
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: first.run_id,
                    native_session_id: Some("native-1".into()),
                    source_cursor: None,
                    events: Vec::new(),
                    complete: true,
                    segment_path: None,
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();

        let second = store.writer.prepare_workstream_run(prepare).await.unwrap();
        assert_eq!(second.native_session_id.as_deref(), Some("native-1"));
        assert_eq!(
            status(second.run_id).await,
            (Some("native-1".into()), false)
        );
        assert!(
            store
                .writer
                .accept_managed_run_context(second.run_id)
                .await
                .unwrap()
        );
        assert!(
            !store
                .writer
                .link_managed_run_session(second.run_id, AgentKind::Codex, "native-2")
                .await
                .unwrap()
        );
        assert_eq!(
            status(second.run_id).await,
            (Some("native-1".into()), false)
        );
        assert!(
            store
                .writer
                .link_managed_run_session(second.run_id, AgentKind::Codex, "native-1")
                .await
                .unwrap()
        );
        assert_eq!(status(second.run_id).await, (Some("native-1".into()), true));
        let finish = |native: &str, complete: bool| FinishWorkstreamRun {
            sanitizer: ai_memory_core::Sanitizer::default(),
            run_id: second.run_id,
            native_session_id: Some(native.into()),
            source_cursor: None,
            events: Vec::new(),
            complete,
            segment_path: None,
            exit_code: None,
        };
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                finish("native-1", false),
            )
            .await
            .unwrap();
        assert_eq!(status(second.run_id).await, (Some("native-1".into()), true));
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                finish("native-3", false),
            )
            .await
            .unwrap();
        assert_eq!(
            status(second.run_id).await,
            (Some("native-3".into()), false)
        );
        assert!(
            store
                .writer
                .link_managed_run_session(second.run_id, AgentKind::Codex, "native-3")
                .await
                .unwrap()
        );
        assert_eq!(status(second.run_id).await, (Some("native-3".into()), true));
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                finish("native-4", true),
            )
            .await
            .unwrap();
        assert_eq!(
            status(second.run_id).await,
            (Some("native-4".into()), false)
        );
    }

    #[tokio::test]
    async fn managed_workstream_batches_are_idempotent_and_release_the_lease() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(ws, "managed", None)
            .await
            .unwrap();
        let prepare = PrepareWorkstreamRun {
            scope_by_id: false,
            workspace_id: ws,
            project_id: project,
            repo_fingerprint: "repo".into(),
            worktree_fingerprint: "worktree".into(),
            cwd: "/repo".into(),
            agent: AgentKind::Codex,
            automatic_harness: false,
            available_agents: Vec::new(),
            selection: WorkstreamSelection::Current,
            lease_owner: "test:1".into(),
        };
        let run = store
            .writer
            .prepare_workstream_run(prepare.clone())
            .await
            .unwrap();
        assert!(run.may_adopt_existing_session);
        let busy = store
            .writer
            .prepare_workstream_run(prepare.clone())
            .await
            .unwrap_err();
        assert!(matches!(busy, StoreError::WorkstreamBusy(_)));
        assert!(
            store
                .writer
                .link_managed_run_session(run.run_id, AgentKind::Codex, "native-1")
                .await
                .unwrap()
        );

        let event = NewWorkstreamEvent {
            event_id: "event-1".into(),
            agent: AgentKind::Codex,
            native_session_id: "native-1".into(),
            source_record_id: Some("record-1".into()),
            kind: WorkstreamEventKind::Message,
            role: Some("assistant".into()),
            content: "portable context".into(),
            occurred_at: None,
            metadata: serde_json::json!({}),
        };
        let partial = FinishWorkstreamRun {
            sanitizer: ai_memory_core::Sanitizer::default(),
            run_id: run.run_id,
            native_session_id: Some("native-1".into()),
            source_cursor: None,
            events: vec![event.clone()],
            complete: false,
            segment_path: Some("segment-1.jsonl".into()),
            exit_code: None,
        };
        assert_eq!(
            store
                .writer
                .finish_workstream_run(
                    ManagedRunAuthority::from_auth(
                        ai_memory_core::AuthLevel::Anonymous,
                        None,
                        None,
                        &ai_memory_core::ActorContext::anonymous(),
                        false
                    ),
                    partial.clone()
                )
                .await
                .unwrap()
                .imported_events,
            1
        );
        assert_eq!(
            store
                .writer
                .finish_workstream_run(
                    ManagedRunAuthority::from_auth(
                        ai_memory_core::AuthLevel::Anonymous,
                        None,
                        None,
                        &ai_memory_core::ActorContext::anonymous(),
                        false
                    ),
                    partial
                )
                .await
                .unwrap()
                .imported_events,
            0
        );
        assert_eq!(
            store
                .reader
                .managed_run_status(run.run_id)
                .await
                .unwrap()
                .unwrap()
                .state,
            "active"
        );

        let finished = store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: run.run_id,
                    native_session_id: Some("native-1".into()),
                    source_cursor: Some("cursor-1".into()),
                    events: vec![event],
                    complete: true,
                    segment_path: Some("segment-final.jsonl".into()),
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();
        assert_eq!(finished.imported_events, 0);
        let search = store
            .reader
            .search_workstream_events(
                run.workstream_id,
                "portable".into(),
                10,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap();
        assert_eq!(search.len(), 1);
        assert_eq!(search[0].event_id, "event-1");
        let next = store
            .writer
            .prepare_workstream_run(prepare.clone())
            .await
            .unwrap();
        assert!(!next.may_adopt_existing_session);
        assert_eq!(next.workstream_id, run.workstream_id);
        assert_eq!(next.native_session_id.as_deref(), Some("native-1"));
        assert_eq!(next.source_cursor.as_deref(), Some("cursor-1"));
        assert_eq!(next.sync_through, 1);
        assert!(
            store
                .writer
                .link_managed_run_session(next.run_id, AgentKind::Codex, "native-2")
                .await
                .unwrap()
        );
        let fresh_context = store
            .reader
            .managed_run_context(next.run_id, 256)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fresh_context.sync_after, 0);
        assert_eq!(fresh_context.events.len(), 1);
        assert!(
            store
                .writer
                .accept_managed_run_context(next.run_id)
                .await
                .unwrap()
        );
        assert!(
            !store
                .writer
                .link_managed_run_session(next.run_id, AgentKind::Codex, "native-3")
                .await
                .unwrap(),
            "a delivered run must not be rebound by a nested same-agent process"
        );
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: next.run_id,
                    native_session_id: Some("native-2".into()),
                    source_cursor: Some("cursor-2".into()),
                    events: Vec::new(),
                    complete: true,
                    segment_path: Some("segment-native-2.jsonl".into()),
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();
        let retry = store
            .writer
            .prepare_workstream_run(prepare.clone())
            .await
            .unwrap();
        assert_eq!(retry.native_session_id.as_deref(), Some("native-2"));
        assert_eq!(
            retry.sync_after, 1,
            "delivered context must stay acknowledged"
        );
        assert_eq!(retry.sync_through, 1);
        assert!(
            store
                .writer
                .link_managed_run_session(retry.run_id, AgentKind::Codex, "native-3")
                .await
                .unwrap()
        );
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: retry.run_id,
                    native_session_id: Some("native-3".into()),
                    source_cursor: Some("cursor-3".into()),
                    events: Vec::new(),
                    complete: true,
                    segment_path: Some("segment-native-3.jsonl".into()),
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();
        let undelivered = store.writer.prepare_workstream_run(prepare).await.unwrap();
        assert_eq!(undelivered.native_session_id.as_deref(), Some("native-3"));
        assert_eq!(
            undelivered.sync_after, 0,
            "undelivered context must be retried"
        );
        assert_eq!(undelivered.sync_through, 1);
    }

    #[tokio::test]
    async fn managed_run_cancel_releases_the_lease_immediately() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(workspace, "managed-cancel", None)
            .await
            .unwrap();
        let prepare = PrepareWorkstreamRun {
            scope_by_id: false,
            workspace_id: workspace,
            project_id: project,
            repo_fingerprint: "repo".into(),
            worktree_fingerprint: "worktree".into(),
            cwd: "/repo".into(),
            agent: AgentKind::Codex,
            automatic_harness: false,
            available_agents: Vec::new(),
            selection: WorkstreamSelection::Current,
            lease_owner: "test:1".into(),
        };
        let first = store
            .writer
            .prepare_workstream_run(prepare.clone())
            .await
            .unwrap();
        assert!(
            store
                .writer
                .prepare_workstream_run(prepare.clone())
                .await
                .is_err()
        );
        assert!(store.writer.cancel_managed_run(first.run_id).await.unwrap());
        assert!(
            !store.writer.cancel_managed_run(first.run_id).await.unwrap(),
            "cancel is idempotent once the run is no longer active"
        );
        assert_eq!(
            store
                .reader
                .managed_run_status(first.run_id)
                .await
                .unwrap()
                .unwrap()
                .state,
            "expired"
        );
        store.writer.prepare_workstream_run(prepare).await.unwrap();
    }

    #[tokio::test]
    async fn managed_adoption_stops_after_any_harness_links_the_workstream() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(workspace, "managed", None)
            .await
            .unwrap();
        let prepare = |agent, owner: &str| PrepareWorkstreamRun {
            scope_by_id: false,
            workspace_id: workspace,
            project_id: project,
            repo_fingerprint: "repo".into(),
            worktree_fingerprint: "worktree".into(),
            cwd: "/repo".into(),
            agent,
            automatic_harness: false,
            available_agents: Vec::new(),
            selection: WorkstreamSelection::Current,
            lease_owner: owner.into(),
        };

        let blank = store
            .writer
            .prepare_workstream_run(prepare(AgentKind::Codex, "blank"))
            .await
            .unwrap();
        assert!(blank.may_adopt_existing_session);
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: blank.run_id,
                    native_session_id: None,
                    source_cursor: None,
                    events: Vec::new(),
                    complete: true,
                    segment_path: None,
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();

        let first = store
            .writer
            .prepare_workstream_run(prepare(AgentKind::ClaudeCode, "claude"))
            .await
            .unwrap();
        assert!(
            first.may_adopt_existing_session,
            "a blank run with no native session or portable history remains adoptable"
        );
        assert!(
            store
                .writer
                .link_managed_run_session(first.run_id, AgentKind::ClaudeCode, "claude-native")
                .await
                .unwrap()
        );
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: first.run_id,
                    native_session_id: Some("claude-native".into()),
                    source_cursor: None,
                    events: Vec::new(),
                    complete: true,
                    segment_path: None,
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();

        let codex = store
            .writer
            .prepare_workstream_run(prepare(AgentKind::Codex, "codex"))
            .await
            .unwrap();
        assert!(codex.native_session_id.is_none());
        assert_eq!(
            codex.previous_native_session,
            Some(ai_memory_core::ManagedNativeSessionReference {
                agent: AgentKind::ClaudeCode,
                native_session_id: "claude-native".into(),
            })
        );
        assert!(
            !codex.may_adopt_existing_session,
            "an established Claude workstream must start a fresh Codex session"
        );
        assert!(
            store
                .writer
                .link_managed_run_session(codex.run_id, AgentKind::Codex, "codex-native")
                .await
                .unwrap()
        );
        assert_eq!(
            store
                .reader
                .managed_run_context(codex.run_id, 1)
                .await
                .unwrap()
                .unwrap()
                .previous_native_session,
            Some(ai_memory_core::ManagedNativeSessionReference {
                agent: AgentKind::ClaudeCode,
                native_session_id: "claude-native".into(),
            }),
            "linking the destination must not replace the pinned source"
        );
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: codex.run_id,
                    native_session_id: Some("codex-native".into()),
                    source_cursor: None,
                    events: Vec::new(),
                    complete: true,
                    segment_path: None,
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();

        let same_harness = store
            .writer
            .prepare_workstream_run(prepare(AgentKind::Codex, "codex-again"))
            .await
            .unwrap();
        assert!(same_harness.previous_native_session.is_none());
    }

    #[tokio::test]
    async fn automatic_run_prefers_newest_linked_available_harness() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(workspace, "managed", None)
            .await
            .unwrap();
        let base = |agent, owner: &str| PrepareWorkstreamRun {
            scope_by_id: false,
            workspace_id: workspace,
            project_id: project,
            repo_fingerprint: "repo".into(),
            worktree_fingerprint: "worktree".into(),
            cwd: "/repo".into(),
            agent,
            automatic_harness: false,
            available_agents: Vec::new(),
            selection: WorkstreamSelection::Current,
            lease_owner: owner.into(),
        };
        let claude = store
            .writer
            .prepare_workstream_run(base(AgentKind::ClaudeCode, "claude"))
            .await
            .unwrap();
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: claude.run_id,
                    native_session_id: Some("claude-current".into()),
                    source_cursor: Some("cursor".into()),
                    events: Vec::new(),
                    complete: true,
                    segment_path: None,
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();

        let mut automatic = base(AgentKind::Codex, "automatic");
        automatic.automatic_harness = true;
        automatic.available_agents = vec![AgentKind::Codex, AgentKind::ClaudeCode];
        let resumed = store
            .writer
            .prepare_workstream_run(automatic)
            .await
            .unwrap();
        assert_eq!(resumed.agent, AgentKind::ClaudeCode);
        assert_eq!(resumed.native_session_id.as_deref(), Some("claude-current"));
        assert_eq!(resumed.source_cursor.as_deref(), Some("cursor"));
        assert!(!resumed.may_adopt_existing_session);
    }

    #[tokio::test]
    async fn managed_workstreams_are_isolated_across_workspaces() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let mut runs = Vec::new();

        for (workspace_name, content) in [
            ("workspace-a", "only visible in workspace a"),
            ("workspace-b", "only visible in workspace b"),
        ] {
            let workspace = store
                .writer
                .get_or_create_workspace(workspace_name)
                .await
                .unwrap();
            let project = store
                .writer
                .get_or_create_project(workspace, "shared-name", None)
                .await
                .unwrap();
            let run = store
                .writer
                .prepare_workstream_run(PrepareWorkstreamRun {
                    scope_by_id: false,
                    workspace_id: workspace,
                    project_id: project,
                    repo_fingerprint: "same-repository".into(),
                    worktree_fingerprint: "same-worktree".into(),
                    cwd: "/same/path".into(),
                    agent: AgentKind::Codex,
                    automatic_harness: false,
                    available_agents: Vec::new(),
                    selection: WorkstreamSelection::Current,
                    lease_owner: workspace_name.into(),
                })
                .await
                .unwrap();
            store
                .writer
                .finish_workstream_run(
                    ManagedRunAuthority::from_auth(
                        ai_memory_core::AuthLevel::Anonymous,
                        None,
                        None,
                        &ai_memory_core::ActorContext::anonymous(),
                        false,
                    ),
                    FinishWorkstreamRun {
                        sanitizer: ai_memory_core::Sanitizer::default(),
                        run_id: run.run_id,
                        native_session_id: Some(format!("native-{workspace_name}")),
                        source_cursor: Some("cursor".into()),
                        events: vec![NewWorkstreamEvent {
                            event_id: "same-native-event-id".into(),
                            agent: AgentKind::Codex,
                            native_session_id: format!("native-{workspace_name}"),
                            source_record_id: None,
                            kind: WorkstreamEventKind::Message,
                            role: Some("assistant".into()),
                            content: content.into(),
                            occurred_at: None,
                            metadata: serde_json::json!({}),
                        }],
                        complete: true,
                        segment_path: None,
                        exit_code: Some(0),
                    },
                )
                .await
                .unwrap();
            runs.push(run);
        }

        assert_ne!(runs[0].workstream_id, runs[1].workstream_id);
        let first = store
            .reader
            .search_workstream_events(
                runs[0].workstream_id,
                "visible".into(),
                10,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap();
        let second = store
            .reader
            .search_workstream_events(
                runs[1].workstream_id,
                "visible".into(),
                10,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].content, "only visible in workspace a");
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].content, "only visible in workspace b");
    }

    fn managed_prepare_input(
        ws: WorkspaceId,
        proj: ProjectId,
        owner: &str,
    ) -> PrepareWorkstreamRun {
        PrepareWorkstreamRun {
            scope_by_id: false,
            workspace_id: ws,
            project_id: proj,
            repo_fingerprint: "repo".into(),
            worktree_fingerprint: "worktree".into(),
            cwd: "/repo".into(),
            agent: AgentKind::Codex,
            automatic_harness: false,
            available_agents: Vec::new(),
            selection: WorkstreamSelection::Current,
            lease_owner: owner.into(),
        }
    }

    async fn open_managed_scope(store: &Store, project: &str) -> (WorkspaceId, ProjectId) {
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, project, None)
            .await
            .unwrap();
        (ws, proj)
    }

    fn managed_event(
        event_id: &str,
        agent: AgentKind,
        native: &str,
        content: &str,
    ) -> NewWorkstreamEvent {
        NewWorkstreamEvent {
            event_id: event_id.into(),
            agent,
            native_session_id: native.into(),
            source_record_id: None,
            kind: WorkstreamEventKind::Message,
            role: Some("assistant".into()),
            content: content.into(),
            occurred_at: None,
            metadata: serde_json::json!({}),
        }
    }

    fn complete_finish(
        run_id: ManagedRunId,
        events: Vec<NewWorkstreamEvent>,
    ) -> FinishWorkstreamRun {
        FinishWorkstreamRun {
            sanitizer: ai_memory_core::Sanitizer::default(),
            run_id,
            native_session_id: None,
            source_cursor: None,
            events,
            complete: true,
            segment_path: None,
            exit_code: Some(0),
        }
    }

    fn set_managed_run_lease(db_path: &std::path::Path, run_id: ManagedRunId, lease: i64) {
        let conn = Connection::open(db_path).unwrap();
        conn.execute(
            "UPDATE managed_runs SET lease_expires_at = ?1 WHERE id = ?2",
            params![lease, run_id.as_bytes()],
        )
        .unwrap();
    }

    fn managed_run_lease(db_path: &std::path::Path, run_id: ManagedRunId) -> i64 {
        let conn = Connection::open(db_path).unwrap();
        conn.query_row(
            "SELECT lease_expires_at FROM managed_runs WHERE id = ?1",
            params![run_id.as_bytes()],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn managed_run_heartbeat_extends_only_an_active_run() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-heartbeat").await;
        let run = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();

        // Pull the lease close to expiry; a heartbeat must push it back out.
        let initial = managed_run_lease(store.db_path(), run.run_id);
        set_managed_run_lease(store.db_path(), run.run_id, initial - 5_000_000);
        assert!(
            store
                .writer
                .heartbeat_managed_run(run.run_id)
                .await
                .unwrap()
        );
        assert!(
            managed_run_lease(store.db_path(), run.run_id) >= initial,
            "heartbeat must extend the lease"
        );

        // A still-active launcher can recover after the server was unavailable
        // for longer than one lease window.
        set_managed_run_lease(store.db_path(), run.run_id, 1);
        assert!(
            store
                .writer
                .heartbeat_managed_run(run.run_id)
                .await
                .unwrap()
        );

        // Unknown runs never heartbeat.
        assert!(
            !store
                .writer
                .heartbeat_managed_run(ManagedRunId::new())
                .await
                .unwrap()
        );

        // Neither do finished runs.
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                complete_finish(run.run_id, Vec::new()),
            )
            .await
            .unwrap();
        assert!(
            !store
                .writer
                .heartbeat_managed_run(run.run_id)
                .await
                .unwrap()
        );

        // Once another prepare transaction has claimed the workstream, the
        // superseded run is terminal and cannot displace the replacement.
        let superseded = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:superseded"))
            .await
            .unwrap();
        set_managed_run_lease(store.db_path(), superseded.run_id, 1);
        let replacement = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:replacement"))
            .await
            .unwrap();
        assert!(
            !store
                .writer
                .heartbeat_managed_run(superseded.run_id)
                .await
                .unwrap()
        );
        assert!(
            store
                .writer
                .cancel_managed_run(replacement.run_id)
                .await
                .unwrap()
        );

        // Nor cancelled runs.
        let cancelled = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:2"))
            .await
            .unwrap();
        assert!(
            store
                .writer
                .cancel_managed_run(cancelled.run_id)
                .await
                .unwrap()
        );
        assert!(
            !store
                .writer
                .heartbeat_managed_run(cancelled.run_id)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_lapsed_active_run_boundary_remains_retryable_after_heartbeat() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-lapsed-boundary").await;
        let mut input = managed_prepare_input(ws, proj, "test:lapsed-boundary");
        input.scope_by_id = true;
        let run = store.writer.prepare_workstream_run(input).await.unwrap();
        let identity = ManagedRunHookIdentity {
            run_id: run.run_id,
            agent: AgentKind::Codex,
            cwd: Some("/repo".into()),
            resolved_cwd: None,
            native_session_id: "native-session".into(),
            owner_user: None,
            session_start: true,
            session_boundary: ManagedSessionBoundary::Other,
        };

        set_managed_run_lease(store.db_path(), run.run_id, 1);
        let err = store
            .reader
            .managed_run_pinned_scope(identity)
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::ManagedRunLeaseLapsed));

        assert!(
            store
                .writer
                .heartbeat_managed_run(run.run_id)
                .await
                .unwrap()
        );
        assert_eq!(
            store
                .reader
                .managed_run_pinned_scope(ManagedRunHookIdentity {
                    run_id: run.run_id,
                    agent: AgentKind::Codex,
                    cwd: Some("/repo".into()),
                    resolved_cwd: None,
                    native_session_id: "native-session".into(),
                    owner_user: None,
                    session_start: true,
                    session_boundary: ManagedSessionBoundary::Other,
                })
                .await
                .unwrap(),
            Some((ws, proj))
        );
    }

    #[tokio::test]
    async fn finish_run_after_complete_is_an_idempotent_no_op() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-idempotent-finish").await;
        let run = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();
        assert!(
            store
                .writer
                .link_managed_run_session(run.run_id, AgentKind::Codex, "native-1")
                .await
                .unwrap()
        );

        let finish = FinishWorkstreamRun {
            sanitizer: ai_memory_core::Sanitizer::default(),
            run_id: run.run_id,
            native_session_id: Some("native-1".into()),
            source_cursor: Some("cursor-1".into()),
            events: vec![
                managed_event("ev-1", AgentKind::Codex, "native-1", "first"),
                managed_event("ev-2", AgentKind::Codex, "native-1", "second"),
            ],
            complete: true,
            segment_path: Some("segment.jsonl".into()),
            exit_code: Some(0),
        };
        let first = store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                finish.clone(),
            )
            .await
            .unwrap();
        assert_eq!(first.imported_events, 2);
        assert_eq!(first.latest_sequence, 2);

        // Re-finishing a completed run imports nothing, even with new input.
        let second = store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                finish,
            )
            .await
            .unwrap();
        assert_eq!(second.imported_events, 0);
        assert_eq!(second.latest_sequence, 2);
        assert_eq!(
            store
                .reader
                .managed_run_status(run.run_id)
                .await
                .unwrap()
                .unwrap()
                .state,
            "finished"
        );
        let events = store
            .reader
            .search_workstream_events(
                run.workstream_id,
                String::new(),
                10,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            events.len(),
            2,
            "the no-op finish must not duplicate events"
        );
    }

    #[tokio::test]
    async fn workstream_events_before_pages_backwards_without_gaps() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-before-sequence").await;
        let run = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();
        let events = ["first", "second", "third", "fourth", "fifth"]
            .into_iter()
            .enumerate()
            .map(|(index, content)| {
                managed_event(
                    &format!("ev-{index}"),
                    AgentKind::Codex,
                    "native-1",
                    content,
                )
            })
            .collect();
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: run.run_id,
                    native_session_id: Some("native-1".into()),
                    source_cursor: None,
                    events,
                    complete: true,
                    segment_path: None,
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();

        let newest = store
            .reader
            .search_workstream_events(
                run.workstream_id,
                String::new(),
                10,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap();
        let sequences: Vec<i64> = newest.iter().map(|event| event.sequence).collect();
        assert_eq!(sequences.len(), 5);
        assert!(
            sequences.windows(2).all(|pair| pair[0] > pair[1]),
            "newest-first read must be strictly descending: {sequences:?}"
        );

        let first_page: Vec<i64> = store
            .reader
            .workstream_events_before(
                run.workstream_id,
                sequences[2],
                2,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap()
            .iter()
            .map(|event| event.sequence)
            .collect();
        assert_eq!(first_page, vec![sequences[3], sequences[4]]);
        assert!(
            first_page[0] != first_page[1],
            "the slice must not repeat an event"
        );

        let second_page = store
            .reader
            .workstream_events_before(
                run.workstream_id,
                first_page[1],
                2,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap();
        assert!(second_page.is_empty());
    }

    #[tokio::test]
    async fn finish_run_rejects_cancelled_and_unknown_runs() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-finish-closed").await;
        let run = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();
        assert!(store.writer.cancel_managed_run(run.run_id).await.unwrap());

        let cancelled = store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                complete_finish(run.run_id, Vec::new()),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(cancelled, StoreError::InvalidState(ref msg) if msg.contains("expired")),
            "cancelled runs report their state: {cancelled}"
        );

        let unknown = store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                complete_finish(ManagedRunId::new(), Vec::new()),
            )
            .await
            .unwrap_err();
        assert!(matches!(unknown, StoreError::NotFound(_)));
    }

    #[tokio::test]
    async fn finish_run_rejects_foreign_events_and_rolls_back_the_batch() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-finish-foreign").await;
        let run = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();
        assert!(
            store
                .writer
                .link_managed_run_session(run.run_id, AgentKind::Codex, "native-1")
                .await
                .unwrap()
        );

        // A valid event followed by another agent's event must import nothing.
        let wrong_agent = store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: run.run_id,
                    native_session_id: Some("native-1".into()),
                    source_cursor: None,
                    events: vec![
                        managed_event("ev-1", AgentKind::Codex, "native-1", "valid"),
                        managed_event("ev-2", AgentKind::ClaudeCode, "native-1", "foreign agent"),
                    ],
                    complete: false,
                    segment_path: None,
                    exit_code: None,
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(wrong_agent, StoreError::InvalidState(ref msg) if msg.contains("ev-2")),
            "{wrong_agent}"
        );
        assert!(
            store
                .reader
                .search_workstream_events(
                    run.workstream_id,
                    String::new(),
                    10,
                    ai_memory_core::Sanitizer::default()
                )
                .await
                .unwrap()
                .is_empty(),
            "a rejected batch must roll back its earlier inserts"
        );
        assert_eq!(
            store
                .reader
                .managed_run_status(run.run_id)
                .await
                .unwrap()
                .unwrap()
                .state,
            "active"
        );

        // Events from a different native session are rejected the same way.
        let wrong_session = store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: run.run_id,
                    native_session_id: Some("native-1".into()),
                    source_cursor: None,
                    events: vec![managed_event(
                        "ev-3",
                        AgentKind::Codex,
                        "native-2",
                        "foreign session",
                    )],
                    complete: false,
                    segment_path: None,
                    exit_code: None,
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(wrong_session, StoreError::InvalidState(ref msg) if msg.contains("native session")),
            "{wrong_session}"
        );

        // The run is still usable after the rejected batches.
        let finished = store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: run.run_id,
                    native_session_id: Some("native-1".into()),
                    source_cursor: None,
                    events: vec![managed_event("ev-1", AgentKind::Codex, "native-1", "valid")],
                    complete: true,
                    segment_path: None,
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();
        assert_eq!(finished.imported_events, 1);
        assert_eq!(finished.latest_sequence, 1);
    }

    #[tokio::test]
    async fn accept_context_marks_delivery_only_for_active_runs() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-accept").await;

        assert!(
            !store
                .writer
                .accept_managed_run_context(ManagedRunId::new())
                .await
                .unwrap(),
            "unknown runs cannot accept context"
        );

        let run = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();
        assert!(
            store
                .writer
                .accept_managed_run_context(run.run_id)
                .await
                .unwrap()
        );
        let status = store
            .reader
            .managed_run_status(run.run_id)
            .await
            .unwrap()
            .unwrap();
        assert!(status.context_delivered);
        assert!(
            store
                .writer
                .accept_managed_run_context(run.run_id)
                .await
                .unwrap(),
            "re-acknowledging a live run stays idempotent"
        );

        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                complete_finish(run.run_id, Vec::new()),
            )
            .await
            .unwrap();
        assert!(
            !store
                .writer
                .accept_managed_run_context(run.run_id)
                .await
                .unwrap(),
            "finished runs cannot accept context"
        );

        let cancelled = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:2"))
            .await
            .unwrap();
        assert!(
            store
                .writer
                .cancel_managed_run(cancelled.run_id)
                .await
                .unwrap()
        );
        assert!(
            !store
                .writer
                .accept_managed_run_context(cancelled.run_id)
                .await
                .unwrap(),
            "cancelled runs cannot accept context"
        );
    }

    #[tokio::test]
    async fn startup_context_snapshot_failure_rolls_back_both_claims() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "startup-snapshot-failure").await;
        let run = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();
        let id = store
            .writer
            .insert_handoff(sanitized(NewHandoff {
                workspace_id: ws,
                project_id: proj,
                from_session_id: None,
                from_agent: AgentKind::ClaudeCode,
                to_agent: None,
                cwd: None,
                summary: "continue".into(),
                open_questions: Vec::new(),
                next_steps: Vec::new(),
                files_touched: Vec::new(),
                owner_user: None,
            }))
            .await
            .unwrap();
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute(
            "UPDATE handoffs SET next_steps = 'invalid-json' WHERE id = ?1",
            rusqlite::params![id.as_bytes()],
        )
        .unwrap();
        let result = store
            .writer
            .accept_startup_context(
                Some(HandoffAcceptance {
                    handoff_id: id,
                    workspace_id: ws,
                    project_id: proj,
                    accepting_agent: AgentKind::Codex,
                    accepting_session: None,
                    accepting_user: None,
                    owner_filter: ai_memory_core::OwnerFilter::Any,
                    receiving_cwd: None,
                }),
                Some(run.run_id),
                None,
                jiff::Timestamp::now(),
            )
            .await;
        assert!(
            result.is_err(),
            "an unreadable snapshot must refuse the whole claim"
        );
        let state: String = conn
            .query_row(
                "SELECT state FROM handoffs WHERE id = ?1",
                rusqlite::params![id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "open", "snapshot decoding must precede the commit");
        assert!(
            store
                .writer
                .accept_managed_run_context(run.run_id)
                .await
                .unwrap(),
            "the failed snapshot must leave the managed packet claimable too"
        );
    }

    #[tokio::test]
    async fn startup_context_claim_is_atomic_and_single_use() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "startup-claim").await;
        let run = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();
        let insert_handoff = || NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_session_id: None,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: None,
            summary: "continue".into(),
            open_questions: Vec::new(),
            next_steps: Vec::new(),
            files_touched: Vec::new(),
            owner_user: None,
        };
        let acceptance = |handoff_id, receiving_cwd| HandoffAcceptance {
            handoff_id,
            workspace_id: ws,
            project_id: proj,
            accepting_agent: AgentKind::Codex,
            accepting_session: None,
            accepting_user: None,
            owner_filter: ai_memory_core::OwnerFilter::Any,
            receiving_cwd,
        };

        let first_handoff = store
            .writer
            .insert_handoff(sanitized(insert_handoff()))
            .await
            .unwrap();
        let accepted = store
            .writer
            .accept_startup_context(
                Some(acceptance(first_handoff, None)),
                Some(run.run_id),
                None,
                jiff::Timestamp::now(),
            )
            .await
            .unwrap();
        assert!(accepted.handoff_accepted);
        assert!(accepted.managed_context_accepted);
        let snapshot = accepted.handoff.unwrap();
        assert_eq!(snapshot.scope.id, first_handoff);
        assert_eq!(snapshot.lifecycle.state, HandoffState::Accepted);
        assert_eq!(snapshot.lifecycle.accepted_by, Some(AgentKind::Codex));
        assert!(snapshot.lifecycle.accepted_at.is_some());
        assert!(
            store
                .reader
                .latest_open_handoff(ws, proj, None, ai_memory_core::OwnerFilter::Any)
                .await
                .unwrap()
                .is_none()
        );

        let second_handoff = store
            .writer
            .insert_handoff(sanitized(insert_handoff()))
            .await
            .unwrap();
        let rejected = store
            .writer
            .accept_startup_context(
                Some(acceptance(second_handoff, None)),
                Some(run.run_id),
                None,
                jiff::Timestamp::now(),
            )
            .await
            .unwrap();
        assert!(
            !rejected.handoff_accepted && !rejected.managed_context_accepted,
            "an already-delivered managed packet must reject the whole claim"
        );
        assert!(rejected.handoff.is_none());
        assert_eq!(
            store
                .reader
                .latest_open_handoff(ws, proj, None, ai_memory_core::OwnerFilter::Any)
                .await
                .unwrap()
                .map(|handoff| handoff.scope.id),
            Some(second_handoff),
            "a failed managed claim must roll back the handoff transition"
        );

        async fn insert_auto_handoff(
            store: &Store,
            workspace_id: WorkspaceId,
            project_id: ProjectId,
            cwd: &str,
        ) -> HandoffId {
            let session_id = SessionId::new();
            store
                .writer
                .begin_session(NewSession {
                    occurred_at: None,
                    id: session_id,
                    workspace_id,
                    project_id,
                    agent_kind: AgentKind::ClaudeCode,
                    cwd: Some(cwd.into()),
                    actor_user: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
            store
                .writer
                .insert_handoff(sanitized(NewHandoff {
                    workspace_id,
                    project_id,
                    from_session_id: Some(session_id),
                    from_agent: AgentKind::ClaudeCode,
                    to_agent: None,
                    cwd: Some(cwd.into()),
                    summary: cwd.into(),
                    open_questions: Vec::new(),
                    next_steps: Vec::new(),
                    files_touched: Vec::new(),
                    owner_user: None,
                }))
                .await
                .unwrap()
        }

        let stale_auto = insert_auto_handoff(&store, ws, proj, "/repo/api").await;
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let selected_auto = insert_auto_handoff(&store, ws, proj, "/repo").await;
        let rejected_auto = store
            .writer
            .accept_startup_context(
                Some(acceptance(selected_auto, Some("/repo/api/src".into()))),
                Some(run.run_id),
                None,
                jiff::Timestamp::now(),
            )
            .await
            .unwrap();
        assert!(!rejected_auto.handoff_accepted && !rejected_auto.managed_context_accepted);
        assert!(rejected_auto.handoff.is_none());
        for handoff_id in [stale_auto, selected_auto] {
            assert_eq!(
                store
                    .reader
                    .handoff_by_id(handoff_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .lifecycle
                    .state,
                HandoffState::Open,
                "a rejected managed claim must not accept or expire automatic handoffs"
            );
        }
    }

    #[tokio::test]
    async fn run_context_delivers_newest_events_in_sequence_order() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-context").await;
        let first = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();
        // Finish without a native session so the next run starts with an
        // undelivered context window spanning the whole ledger.
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                complete_finish(
                    first.run_id,
                    vec![
                        managed_event("ev-1", AgentKind::Codex, "native-x", "one"),
                        managed_event("ev-2", AgentKind::Codex, "native-x", "two"),
                        managed_event("ev-3", AgentKind::Codex, "native-x", "three"),
                    ],
                ),
            )
            .await
            .unwrap();

        let second = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:2"))
            .await
            .unwrap();
        assert_eq!(second.workstream_id, first.workstream_id);
        assert_eq!(second.sync_after, 0);
        assert_eq!(second.sync_through, 3);

        let context = store
            .reader
            .managed_run_context(second.run_id, 256)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(context.workstream_name, "default");
        assert_eq!(context.sync_after, 0);
        assert_eq!(context.sync_through, 3);
        assert!(!context.context_delivered);
        let ids: Vec<&str> = context.events.iter().map(|e| e.event_id.as_str()).collect();
        assert_eq!(ids, ["ev-1", "ev-2", "ev-3"], "ascending sequence order");
        let sequences: Vec<i64> = context.events.iter().map(|e| e.sequence).collect();
        assert_eq!(sequences, [1, 2, 3]);

        // A capped window keeps the newest events, still ascending.
        let capped = store
            .reader
            .managed_run_context(second.run_id, 2)
            .await
            .unwrap()
            .unwrap();
        let capped_ids: Vec<&str> = capped.events.iter().map(|e| e.event_id.as_str()).collect();
        assert_eq!(capped_ids, ["ev-2", "ev-3"]);

        // Accepting marks the delivery on the run's own context only.
        assert!(
            store
                .writer
                .accept_managed_run_context(second.run_id)
                .await
                .unwrap()
        );
        assert!(
            store
                .reader
                .managed_run_context(second.run_id, 256)
                .await
                .unwrap()
                .unwrap()
                .context_delivered
        );

        // Finished and unknown runs have no active context window.
        assert!(
            store
                .reader
                .managed_run_context(first.run_id, 256)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .reader
                .managed_run_context(ManagedRunId::new(), 256)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .reader
                .managed_run_status(ManagedRunId::new())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn search_events_tails_in_descending_order_and_clamps_the_limit() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-search").await;
        let run = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                complete_finish(
                    run.run_id,
                    vec![
                        managed_event("ev-1", AgentKind::Codex, "native-x", "alpha one"),
                        managed_event("ev-2", AgentKind::Codex, "native-x", "alpha two"),
                        managed_event("ev-3", AgentKind::Codex, "native-x", "alpha zebra three"),
                        managed_event("ev-4", AgentKind::Codex, "native-x", "alpha four"),
                        managed_event("ev-5", AgentKind::Codex, "native-x", "alpha five"),
                    ],
                ),
            )
            .await
            .unwrap();

        let ids = |events: Vec<ai_memory_core::WorkstreamEvent>| -> Vec<String> {
            events.into_iter().map(|e| e.event_id).collect()
        };

        // An empty query tails the ledger, newest first.
        let all = store
            .reader
            .search_workstream_events(
                run.workstream_id,
                String::new(),
                10,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap();
        assert_eq!(ids(all), ["ev-5", "ev-4", "ev-3", "ev-2", "ev-1"]);

        let top_two = store
            .reader
            .search_workstream_events(
                run.workstream_id,
                String::new(),
                2,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap();
        assert_eq!(ids(top_two), ["ev-5", "ev-4"]);

        // The limit is clamped into 1..=100.
        let clamped_low = store
            .reader
            .search_workstream_events(
                run.workstream_id,
                String::new(),
                0,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap();
        assert_eq!(ids(clamped_low), ["ev-5"]);
        let clamped_high = store
            .reader
            .search_workstream_events(
                run.workstream_id,
                String::new(),
                500,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap();
        assert_eq!(clamped_high.len(), 5);

        // A text query matches through FTS only, and the `field:` prefixes
        // accepted by the search surface are stripped before matching.
        let fts = store
            .reader
            .search_workstream_events(
                run.workstream_id,
                "zebra".into(),
                10,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap();
        assert_eq!(ids(fts), ["ev-3"]);
        for prefixed in ["title:zebra", "body:zebra", "content:zebra"] {
            let hit = store
                .reader
                .search_workstream_events(
                    run.workstream_id,
                    prefixed.into(),
                    10,
                    ai_memory_core::Sanitizer::default(),
                )
                .await
                .unwrap();
            assert_eq!(ids(hit), ["ev-3"], "prefix must be stripped: {prefixed}");
        }
    }

    /// The column prefixes the event search strips are filters only at the
    /// start of a word. `subtitle:rendering` used to lose its `title:` and
    /// search for `subrendering`, and `somebody: help` lost the word
    /// `somebody`.
    #[tokio::test]
    async fn search_events_only_strips_unquoted_column_prefixes_at_word_starts() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-search-words").await;
        let run = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                complete_finish(
                    run.run_id,
                    vec![
                        managed_event(
                            "ev-1",
                            AgentKind::Codex,
                            "native-x",
                            "subtitle rendering broke",
                        ),
                        managed_event("ev-2", AgentKind::Codex, "native-x", "somebody asked"),
                        managed_event("ev-3", AgentKind::Codex, "native-x", "unrelated"),
                        managed_event("ev-4", AgentKind::Codex, "native-x", "title: release notes"),
                        managed_event("ev-5", AgentKind::Codex, "native-x", "release notes"),
                    ],
                ),
            )
            .await
            .unwrap();

        let search = |query: &str| {
            let reader = store.reader.clone();
            let query = query.to_string();
            let workstream_id = run.workstream_id;
            async move {
                reader
                    .search_workstream_events(
                        workstream_id,
                        query,
                        10,
                        ai_memory_core::Sanitizer::default(),
                    )
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|e| e.event_id)
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(search("subtitle:rendering").await, ["ev-1"]);
        assert_eq!(search("somebody:").await, ["ev-2"]);
        // A real column prefix is still stripped, including inside a group.
        assert_eq!(search("(title:somebody)").await, ["ev-2"]);
        // Inside a phrase, "title" is part of the event text.
        assert_eq!(search(r#""title: release notes""#).await, ["ev-4"]);
        assert_eq!(search(r#"body:"title: release notes""#).await, ["ev-4"]);
    }

    #[tokio::test]
    async fn link_native_session_rejects_blank_wrong_agent_and_inactive_targets() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-link").await;
        let run = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();

        for blank in ["", "   "] {
            assert!(
                !store
                    .writer
                    .link_managed_run_session(run.run_id, AgentKind::Codex, blank)
                    .await
                    .unwrap(),
                "blank native session ids are ignored"
            );
        }
        assert!(
            !store
                .writer
                .link_managed_run_session(run.run_id, AgentKind::ClaudeCode, "native-1")
                .await
                .unwrap(),
            "a different harness cannot claim the run"
        );
        assert!(
            !store
                .writer
                .link_managed_run_session(ManagedRunId::new(), AgentKind::Codex, "native-1")
                .await
                .unwrap(),
            "unknown runs cannot be linked"
        );

        assert!(
            store
                .writer
                .link_managed_run_session(run.run_id, AgentKind::Codex, "native-1")
                .await
                .unwrap()
        );
        assert_eq!(
            store
                .reader
                .managed_run_status(run.run_id)
                .await
                .unwrap()
                .unwrap()
                .native_session_id
                .as_deref(),
            Some("native-1")
        );

        assert!(store.writer.cancel_managed_run(run.run_id).await.unwrap());
        assert!(
            !store
                .writer
                .link_managed_run_session(run.run_id, AgentKind::Codex, "native-2")
                .await
                .unwrap(),
            "inactive runs cannot be linked"
        );
    }

    #[tokio::test]
    async fn workstream_selection_validates_names_and_finds_existing() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-selection").await;
        let prepare = |selection| PrepareWorkstreamRun {
            scope_by_id: false,
            selection,
            ..managed_prepare_input(ws, proj, "test:1")
        };

        let created = store
            .writer
            .prepare_workstream_run(prepare(WorkstreamSelection::New("alpha".into())))
            .await
            .unwrap();
        assert_eq!(created.workstream_name, "alpha");
        assert!(
            store
                .writer
                .cancel_managed_run(created.run_id)
                .await
                .unwrap()
        );

        let named = store
            .writer
            .prepare_workstream_run(prepare(WorkstreamSelection::Named("alpha".into())))
            .await
            .unwrap();
        assert_eq!(named.workstream_id, created.workstream_id);
        assert!(store.writer.cancel_managed_run(named.run_id).await.unwrap());

        let duplicate = store
            .writer
            .prepare_workstream_run(prepare(WorkstreamSelection::New("alpha".into())))
            .await
            .unwrap_err();
        assert!(matches!(duplicate, StoreError::Duplicate(_)));

        let missing = store
            .writer
            .prepare_workstream_run(prepare(WorkstreamSelection::Named("missing".into())))
            .await
            .unwrap_err();
        assert!(matches!(missing, StoreError::NotFound(_)));

        for invalid in ["bad/name", "bad\\name", "   ", ""] {
            let err = store
                .writer
                .prepare_workstream_run(prepare(WorkstreamSelection::New(invalid.into())))
                .await
                .unwrap_err();
            assert!(
                matches!(err, StoreError::InvalidState(_)),
                "invalid name '{invalid}' must be rejected: {err}"
            );
        }
    }

    #[tokio::test]
    async fn recent_workstreams_are_checkout_local_and_include_linked_harnesses() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-list").await;
        let prepare = |name: &str, agent| PrepareWorkstreamRun {
            scope_by_id: false,
            agent,
            selection: WorkstreamSelection::New(name.into()),
            ..managed_prepare_input(ws, proj, name)
        };

        let older = store
            .writer
            .prepare_workstream_run(prepare("older", AgentKind::OpenCode))
            .await
            .unwrap();
        let current = store
            .writer
            .prepare_workstream_run(prepare("current", AgentKind::Codex))
            .await
            .unwrap();
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: current.run_id,
                    native_session_id: Some("codex-native".into()),
                    source_cursor: None,
                    events: Vec::new(),
                    complete: true,
                    segment_path: None,
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();
        let claude = store
            .writer
            .prepare_workstream_run(PrepareWorkstreamRun {
                scope_by_id: false,
                agent: AgentKind::ClaudeCode,
                selection: WorkstreamSelection::Named("current".into()),
                ..managed_prepare_input(ws, proj, "claude")
            })
            .await
            .unwrap();
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: claude.run_id,
                    native_session_id: Some("claude-native".into()),
                    source_cursor: None,
                    events: Vec::new(),
                    complete: true,
                    segment_path: None,
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();
        // A non-current workstream may finish later and therefore be more
        // recently active; the selected workstream must still lead the list.
        store
            .writer
            .finish_workstream_run(
                ManagedRunAuthority::from_auth(
                    ai_memory_core::AuthLevel::Anonymous,
                    None,
                    None,
                    &ai_memory_core::ActorContext::anonymous(),
                    false,
                ),
                FinishWorkstreamRun {
                    sanitizer: ai_memory_core::Sanitizer::default(),
                    run_id: older.run_id,
                    native_session_id: Some("open-code-native".into()),
                    source_cursor: None,
                    events: Vec::new(),
                    complete: true,
                    segment_path: None,
                    exit_code: Some(0),
                },
            )
            .await
            .unwrap();

        let hidden = store
            .writer
            .prepare_workstream_run(PrepareWorkstreamRun {
                scope_by_id: false,
                repo_fingerprint: "other-repo".into(),
                worktree_fingerprint: "other-worktree".into(),
                selection: WorkstreamSelection::New("hidden".into()),
                ..managed_prepare_input(ws, proj, "hidden")
            })
            .await
            .unwrap();
        store
            .writer
            .cancel_managed_run(hidden.run_id)
            .await
            .unwrap();

        let rows = store
            .reader
            .recent_workstreams(ws, proj, "repo".into(), "worktree".into(), 20)
            .await
            .unwrap();
        assert_eq!(
            rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            ["current", "older"]
        );
        assert!(rows[0].current);
        assert!(!rows[1].current);
        assert_eq!(
            rows[0].linked_harnesses,
            [AgentKind::ClaudeCode, AgentKind::Codex]
        );
        assert_eq!(rows[1].linked_harnesses, [AgentKind::OpenCode]);
        assert!(rows[0].last_active_at >= rows[0].created_at);
        let limited = store
            .reader
            .recent_workstreams(ws, proj, "repo".into(), "worktree".into(), 1)
            .await
            .unwrap();
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].workstream_id, current.workstream_id);
        assert!(limited[0].current);
        assert_eq!(
            limited[0].linked_harnesses,
            [AgentKind::ClaudeCode, AgentKind::Codex]
        );
        let second_page = store
            .reader
            .recent_workstreams_page(ws, proj, "repo".into(), "worktree".into(), 1, 1)
            .await
            .unwrap();
        assert_eq!(second_page.len(), 1);
        assert_eq!(second_page[0].workstream_id, older.workstream_id);
        assert_eq!(second_page[0].linked_harnesses, [AgentKind::OpenCode]);
        assert!(!second_page[0].current);
        assert!(
            store
                .reader
                .recent_workstreams_page(ws, proj, "repo".into(), "worktree".into(), 1, 2)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn recent_workstreams_do_not_leak_across_workspaces() {
        // Two workspaces can hold a project of the same name over the very
        // same clone, so repo/worktree identity alone does not separate them:
        // only the scope columns do.
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (mine, mine_proj) = open_managed_scope(&store, "shared-name").await;
        let theirs = store
            .writer
            .get_or_create_workspace("other-workspace")
            .await
            .unwrap();
        let theirs_proj = store
            .writer
            .get_or_create_project(theirs, "shared-name", None)
            .await
            .unwrap();

        for (ws, proj, name) in [(mine, mine_proj, "mine"), (theirs, theirs_proj, "theirs")] {
            store
                .writer
                .prepare_workstream_run(PrepareWorkstreamRun {
                    scope_by_id: false,
                    selection: WorkstreamSelection::New(name.into()),
                    ..managed_prepare_input(ws, proj, name)
                })
                .await
                .unwrap();
        }

        async fn visible(store: &Store, ws: WorkspaceId, proj: ProjectId) -> Vec<String> {
            store
                .reader
                .recent_workstreams(ws, proj, "repo".into(), "worktree".into(), 20)
                .await
                .unwrap()
                .into_iter()
                .map(|row| row.name)
                .collect()
        }
        assert_eq!(visible(&store, mine, mine_proj).await, ["mine"]);
        assert_eq!(visible(&store, theirs, theirs_proj).await, ["theirs"]);
        // A real workspace paired with the other one's project must not fall
        // back to either list.
        assert!(visible(&store, mine, theirs_proj).await.is_empty());
    }

    /// Create `names` as workstreams in one checkout, newest last, and hand
    /// back each one's `(workstream, run)` pair. Preparing is the only way to
    /// create a workstream, so every seeded row also owns a live run lease.
    async fn seed_workstreams(
        store: &Store,
        ws: WorkspaceId,
        proj: ProjectId,
        names: &[&str],
    ) -> Vec<(WorkstreamId, ManagedRunId)> {
        let mut ids = Vec::new();
        for name in names {
            let prepared = store
                .writer
                .prepare_workstream_run(PrepareWorkstreamRun {
                    scope_by_id: false,
                    selection: WorkstreamSelection::New((*name).into()),
                    ..managed_prepare_input(ws, proj, name)
                })
                .await
                .unwrap();
            ids.push((prepared.workstream_id, prepared.run_id));
        }
        ids
    }

    fn rename_input(
        ws: WorkspaceId,
        proj: ProjectId,
        selector: WorkstreamSelector,
        to: &str,
    ) -> RenameWorkstream {
        RenameWorkstream {
            workspace_id: ws,
            project_id: proj,
            repo_fingerprint: "repo".into(),
            worktree_fingerprint: "worktree".into(),
            selector,
            new_name: to.into(),
        }
    }

    #[tokio::test]
    async fn rename_retitles_by_name_or_id_and_keeps_the_stable_id() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "proj").await;
        let seeded = seed_workstreams(&store, ws, proj, &["alpha", "beta"]).await;
        let ids: Vec<WorkstreamId> = seeded.iter().map(|(id, _)| *id).collect();
        let run_ids: Vec<ManagedRunId> = seeded.iter().map(|(_, run)| *run).collect();

        let by_name = store
            .writer
            .rename_workstream(rename_input(
                ws,
                proj,
                WorkstreamSelector::Name("alpha".into()),
                "alpha-renamed",
            ))
            .await
            .unwrap();
        assert_eq!(by_name.from, "alpha");
        assert_eq!(by_name.to, "alpha-renamed");
        // The id is what the ledger and `workstream-search` key on, so a
        // rename that minted a new one would orphan the history.
        assert_eq!(by_name.workstream_id, ids[0]);

        let by_id = store
            .writer
            .rename_workstream(rename_input(
                ws,
                proj,
                WorkstreamSelector::Id(ids[1]),
                "beta-renamed",
            ))
            .await
            .unwrap();
        assert_eq!(by_id.from, "beta");
        assert_eq!(by_id.workstream_id, ids[1]);

        // Both new names are selectable, which is the whole point of the
        // rename. Seeding left a live lease on each workstream, so release
        // them first: `Named` selection refuses a busy workstream, and that
        // refusal would mask whether the name resolved at all.
        for run_id in &run_ids {
            assert!(store.writer.cancel_managed_run(*run_id).await.unwrap());
        }
        for name in ["alpha-renamed", "beta-renamed"] {
            store
                .writer
                .prepare_workstream_run(PrepareWorkstreamRun {
                    scope_by_id: false,
                    selection: WorkstreamSelection::Named(name.into()),
                    ..managed_prepare_input(ws, proj, name)
                })
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn rename_does_not_reorder_the_discovery_listing() {
        // Relabelling is not activity. If a rename bumped `updated_at` the
        // renamed row would jump its peers, and if it bumped `selected_at` a
        // bare `ai-memory run` would silently resume a different workstream —
        // both as a side effect of fixing a typo.
        //
        // Three rows, not two: `is_current` leads the ORDER BY, so the
        // current workstream sorts first whatever its timestamps say. Only a
        // pair of non-current rows can show an `updated_at` bump at all.
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "proj").await;
        seed_workstreams(&store, ws, proj, &["oldest", "middle", "current"]).await;

        async fn listing(store: &Store, ws: WorkspaceId, proj: ProjectId) -> Vec<(String, bool)> {
            store
                .reader
                .recent_workstreams(ws, proj, "repo".into(), "worktree".into(), 20)
                .await
                .unwrap()
                .into_iter()
                .map(|row| (row.name, row.current))
                .collect()
        }
        let before = listing(&store, ws, proj).await;
        assert_eq!(
            before,
            [
                ("current".to_owned(), true),
                ("middle".to_owned(), false),
                ("oldest".to_owned(), false),
            ]
        );

        store
            .writer
            .rename_workstream(rename_input(
                ws,
                proj,
                WorkstreamSelector::Name("oldest".into()),
                "oldest-renamed",
            ))
            .await
            .unwrap();

        // `oldest-renamed` must stay behind `middle`: it was renamed, not
        // worked on. A bumped `updated_at` would put it second.
        assert_eq!(
            listing(&store, ws, proj).await,
            [
                ("current".to_owned(), true),
                ("middle".to_owned(), false),
                ("oldest-renamed".to_owned(), false),
            ]
        );

        // Renaming the current workstream must not hand `current` to anyone
        // else either, which a bumped `selected_at` on the wrong row would do.
        store
            .writer
            .rename_workstream(rename_input(
                ws,
                proj,
                WorkstreamSelector::Name("oldest-renamed".into()),
                "oldest-again",
            ))
            .await
            .unwrap();
        let after = listing(&store, ws, proj).await;
        assert_eq!(after[0], ("current".to_owned(), true));
        assert_eq!(after[2].0, "oldest-again");
    }

    #[tokio::test]
    async fn rename_refuses_a_name_another_workstream_holds() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "proj").await;
        seed_workstreams(&store, ws, proj, &["alpha", "beta"]).await;

        let failure = store
            .writer
            .rename_workstream(rename_input(
                ws,
                proj,
                WorkstreamSelector::Name("alpha".into()),
                "beta",
            ))
            .await
            .unwrap_err();
        assert!(
            matches!(&failure, StoreError::WorkstreamNameTaken(name) if name == "beta"),
            "expected a named collision, got {failure:?}"
        );

        // Renaming onto its own current name writes nothing and is not an
        // error, so a repeated command stays safe.
        let noop = store
            .writer
            .rename_workstream(rename_input(
                ws,
                proj,
                WorkstreamSelector::Name("alpha".into()),
                "alpha",
            ))
            .await
            .unwrap();
        assert_eq!((noop.from.as_str(), noop.to.as_str()), ("alpha", "alpha"));
    }

    #[tokio::test]
    async fn rename_cannot_reach_a_workstream_outside_the_resolved_scope() {
        // `workstreams.id` is globally unique, so the id selector would be a
        // cross-scope write primitive without the checkout predicate.
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (mine, mine_proj) = open_managed_scope(&store, "shared-name").await;
        let theirs = store
            .writer
            .get_or_create_workspace("other-workspace")
            .await
            .unwrap();
        let theirs_proj = store
            .writer
            .get_or_create_project(theirs, "shared-name", None)
            .await
            .unwrap();
        let theirs_ids = seed_workstreams(&store, theirs, theirs_proj, &["theirs"]).await;
        let theirs_workstream = theirs_ids[0].0;
        seed_workstreams(&store, mine, mine_proj, &["mine"]).await;

        let by_id = store
            .writer
            .rename_workstream(rename_input(
                mine,
                mine_proj,
                WorkstreamSelector::Id(theirs_workstream),
                "stolen",
            ))
            .await
            .unwrap_err();
        assert!(
            matches!(by_id, StoreError::NotFound(_)),
            "an id from another workspace must read as absent, got {by_id:?}"
        );

        let by_name = store
            .writer
            .rename_workstream(rename_input(
                mine,
                mine_proj,
                WorkstreamSelector::Name("theirs".into()),
                "stolen",
            ))
            .await
            .unwrap_err();
        assert!(matches!(by_name, StoreError::NotFound(_)));

        // The other workspace's row is untouched by either attempt.
        let theirs_names: Vec<String> = store
            .reader
            .recent_workstreams(theirs, theirs_proj, "repo".into(), "worktree".into(), 20)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.name)
            .collect();
        assert_eq!(theirs_names, ["theirs"]);
    }

    #[tokio::test]
    async fn rename_rejects_a_name_that_run_new_would_reject() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "proj").await;
        seed_workstreams(&store, ws, proj, &["alpha"]).await;

        for bad in ["", "   ", "has/slash", "has\\backslash", "ctrl\u{1}char"] {
            let failure = store
                .writer
                .rename_workstream(rename_input(
                    ws,
                    proj,
                    WorkstreamSelector::Name("alpha".into()),
                    bad,
                ))
                .await
                .unwrap_err();
            assert!(
                matches!(failure, StoreError::InvalidState(_)),
                "name {bad:?} should be rejected, got {failure:?}"
            );
        }
    }

    #[tokio::test]
    async fn legacy_workstream_fingerprints_migrate_on_select_list_and_rename() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-legacy-migration").await;

        let legacy = || LegacyWorkstreamFingerprints {
            repo_fingerprint: "legacy-repo".into(),
            worktree_fingerprint: "legacy-tree".into(),
        };
        let prepare_on =
            |repo: &str, tree: &str, selection: WorkstreamSelection| PrepareWorkstreamRun {
                scope_by_id: false,
                repo_fingerprint: repo.into(),
                worktree_fingerprint: tree.into(),
                selection,
                ..managed_prepare_input(ws, proj, "test:1")
            };

        // 1. Seed a legacy workstream, then select it via Named on canonical fingerprints.
        let legacy_named = store
            .writer
            .prepare_workstream_run(prepare_on(
                "legacy-repo",
                "legacy-tree",
                WorkstreamSelection::New("feature-a".into()),
            ))
            .await
            .unwrap();
        store
            .writer
            .cancel_managed_run(legacy_named.run_id)
            .await
            .unwrap();

        let migrated_named = store
            .writer
            .prepare_workstream_run_with_legacy(
                prepare_on(
                    "canonical-repo",
                    "canonical-tree",
                    WorkstreamSelection::Named("feature-a".into()),
                ),
                Some(legacy()),
                None,
                false,
                false,
            )
            .await
            .unwrap();
        assert_eq!(migrated_named.workstream_id, legacy_named.workstream_id);
        assert_eq!(migrated_named.workstream_name, "feature-a");
        store
            .writer
            .cancel_managed_run(migrated_named.run_id)
            .await
            .unwrap();

        // After migration, canonical queries without legacy aliases find it directly.
        let canonical_list = store
            .reader
            .recent_workstreams(
                ws,
                proj,
                "canonical-repo".into(),
                "canonical-tree".into(),
                10,
            )
            .await
            .unwrap();
        assert_eq!(canonical_list.len(), 1);
        assert_eq!(canonical_list[0].workstream_id, legacy_named.workstream_id);

        // 2. Seed another legacy workstream in a fresh checkout key, then migrate via Current.
        let legacy_current = store
            .writer
            .prepare_workstream_run(prepare_on(
                "legacy-repo-2",
                "legacy-tree-2",
                WorkstreamSelection::New("wip".into()),
            ))
            .await
            .unwrap();
        store
            .writer
            .cancel_managed_run(legacy_current.run_id)
            .await
            .unwrap();

        let migrated_current = store
            .writer
            .prepare_workstream_run_with_legacy(
                prepare_on(
                    "canonical-repo-2",
                    "canonical-tree-2",
                    WorkstreamSelection::Current,
                ),
                Some(LegacyWorkstreamFingerprints {
                    repo_fingerprint: "legacy-repo-2".into(),
                    worktree_fingerprint: "legacy-tree-2".into(),
                }),
                None,
                false,
                false,
            )
            .await
            .unwrap();
        assert_eq!(migrated_current.workstream_id, legacy_current.workstream_id);
        assert_eq!(migrated_current.workstream_name, "wip");
        store
            .writer
            .cancel_managed_run(migrated_current.run_id)
            .await
            .unwrap();

        // 3. Seed a legacy workstream and migrate via list_recent_migrating.
        let legacy_listed = store
            .writer
            .prepare_workstream_run(prepare_on(
                "legacy-repo-3",
                "legacy-tree-3",
                WorkstreamSelection::New("listed".into()),
            ))
            .await
            .unwrap();
        store
            .writer
            .cancel_managed_run(legacy_listed.run_id)
            .await
            .unwrap();

        let listed = store
            .writer
            .recent_workstreams_page_migrating(
                ws,
                proj,
                "canonical-repo-3".into(),
                "canonical-tree-3".into(),
                Some(LegacyWorkstreamFingerprints {
                    repo_fingerprint: "legacy-repo-3".into(),
                    worktree_fingerprint: "legacy-tree-3".into(),
                }),
                10,
                0,
            )
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].workstream_id, legacy_listed.workstream_id);
        // Verify persisted under canonical coordinates.
        let persisted = store
            .reader
            .recent_workstreams(
                ws,
                proj,
                "canonical-repo-3".into(),
                "canonical-tree-3".into(),
                10,
            )
            .await
            .unwrap();
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].workstream_id, legacy_listed.workstream_id);

        // 4. Seed a legacy workstream and migrate via rename_with_legacy.
        let legacy_renamed = store
            .writer
            .prepare_workstream_run(prepare_on(
                "legacy-repo-4",
                "legacy-tree-4",
                WorkstreamSelection::New("old-name".into()),
            ))
            .await
            .unwrap();
        store
            .writer
            .cancel_managed_run(legacy_renamed.run_id)
            .await
            .unwrap();

        let renamed = store
            .writer
            .rename_workstream_with_legacy(
                RenameWorkstream {
                    workspace_id: ws,
                    project_id: proj,
                    repo_fingerprint: "canonical-repo-4".into(),
                    worktree_fingerprint: "canonical-tree-4".into(),
                    selector: WorkstreamSelector::Name("old-name".into()),
                    new_name: "new-name".into(),
                },
                Some(LegacyWorkstreamFingerprints {
                    repo_fingerprint: "legacy-repo-4".into(),
                    worktree_fingerprint: "legacy-tree-4".into(),
                }),
            )
            .await
            .unwrap();
        assert_eq!(renamed.workstream_id, legacy_renamed.workstream_id);
        assert_eq!(renamed.from, "old-name");
        assert_eq!(renamed.to, "new-name");
        let after_rename = store
            .reader
            .recent_workstreams(
                ws,
                proj,
                "canonical-repo-4".into(),
                "canonical-tree-4".into(),
                10,
            )
            .await
            .unwrap();
        assert_eq!(after_rename.len(), 1);
        assert_eq!(after_rename[0].name, "new-name");
    }

    #[tokio::test]
    async fn legacy_workstream_migration_disambiguates_name_collisions() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-legacy-collision").await;

        let prepare_on =
            |repo: &str, tree: &str, selection: WorkstreamSelection| PrepareWorkstreamRun {
                scope_by_id: false,
                repo_fingerprint: repo.into(),
                worktree_fingerprint: tree.into(),
                selection,
                ..managed_prepare_input(ws, proj, "test:1")
            };

        let legacy_ws = store
            .writer
            .prepare_workstream_run(prepare_on(
                "legacy-repo",
                "legacy-tree",
                WorkstreamSelection::New("default".into()),
            ))
            .await
            .unwrap();
        store
            .writer
            .cancel_managed_run(legacy_ws.run_id)
            .await
            .unwrap();

        let canonical_ws = store
            .writer
            .prepare_workstream_run(prepare_on(
                "canonical-repo",
                "canonical-tree",
                WorkstreamSelection::New("default".into()),
            ))
            .await
            .unwrap();
        store
            .writer
            .cancel_managed_run(canonical_ws.run_id)
            .await
            .unwrap();

        let listed = store
            .writer
            .recent_workstreams_page_migrating(
                ws,
                proj,
                "canonical-repo".into(),
                "canonical-tree".into(),
                Some(LegacyWorkstreamFingerprints {
                    repo_fingerprint: "legacy-repo".into(),
                    worktree_fingerprint: "legacy-tree".into(),
                }),
                10,
                0,
            )
            .await
            .unwrap();
        assert_eq!(listed.len(), 2, "both colliding workstreams must be kept");

        let kept_canonical = listed
            .iter()
            .find(|row| row.workstream_id == canonical_ws.workstream_id)
            .expect("canonical workstream must remain intact");
        assert_eq!(kept_canonical.name, "default");

        let kept_legacy = listed
            .iter()
            .find(|row| row.workstream_id == legacy_ws.workstream_id)
            .expect("legacy workstream must be preserved with disambiguated name");
        assert!(
            kept_legacy.name.starts_with("default-legacy-"),
            "unexpected disambiguated name: {}",
            kept_legacy.name
        );
    }

    #[tokio::test]
    async fn prepare_expires_a_stale_lease_and_reopens_the_workstream() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = open_managed_scope(&store, "managed-expiry").await;
        let stale = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:1"))
            .await
            .unwrap();

        // Force the lease into the past; the next prepare must expire the run
        // instead of reporting the workstream busy.
        set_managed_run_lease(store.db_path(), stale.run_id, 1);
        let reopened = store
            .writer
            .prepare_workstream_run(managed_prepare_input(ws, proj, "test:2"))
            .await
            .unwrap();
        assert_ne!(reopened.run_id, stale.run_id);
        assert_eq!(reopened.workstream_id, stale.workstream_id);
        assert_eq!(
            store
                .reader
                .managed_run_status(stale.run_id)
                .await
                .unwrap()
                .unwrap()
                .state,
            "expired"
        );
        assert_eq!(
            store
                .reader
                .managed_run_status(reopened.run_id)
                .await
                .unwrap()
                .unwrap()
                .state,
            "active"
        );
    }
    /// Bi-temporal-lite (docs/temporal.md): entity-link windows follow
    /// page supersession, and `as_of` returns what the store knew at
    /// that instant — including versions that have since been replaced.
    #[tokio::test]
    async fn as_of_returns_the_version_that_was_valid_then() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "temporal", None)
            .await
            .unwrap();

        // v1 carries the entity.
        let mut v1 = sample_page(ws, proj, "notes/db.md", "we use postgres");
        v1.entities = vec!["postgres".into()];
        let v1_id = store.writer.upsert_page(v1).await.unwrap();
        let between = jiff::Timestamp::now().as_microsecond();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;

        // v2 supersedes; the entity moved on.
        let mut v2 = sample_page(ws, proj, "notes/db.md", "we migrated to sqlite");
        v2.entities = vec!["sqlite".into()];
        let v2_id = store.writer.upsert_page(v2).await.unwrap();
        assert_ne!(v1_id, v2_id);

        // Current query: postgres is gone.
        let now_hits = store
            .reader
            .entity_hits_for_project(ws, proj, "postgres", 10, None)
            .await
            .unwrap();
        assert!(now_hits.is_empty(), "{now_hits:?}");

        // as_of between v1 and v2: the superseded version answers.
        let then_hits = store
            .reader
            .entity_hits_for_project_at(ws, proj, "postgres", 10, None, Some(between), false)
            .await
            .unwrap();
        assert_eq!(then_hits.len(), 1, "{then_hits:?}");
        assert_eq!(then_hits[0].hit.id, v1_id);

        // as_of now: identical to the default view for the new entity.
        let sqlite_now = store
            .reader
            .entity_hits_for_project_at(
                ws,
                proj,
                "sqlite",
                10,
                None,
                Some(jiff::Timestamp::now().as_microsecond()),
                false,
            )
            .await
            .unwrap();
        assert_eq!(sqlite_now.len(), 1);
        assert_eq!(sqlite_now[0].hit.id, v2_id);

        // And before v1 existed: nothing was known.
        let before = store
            .reader
            .entity_hits_for_project_at(ws, proj, "postgres", 10, None, Some(1), false)
            .await
            .unwrap();
        assert!(before.is_empty(), "{before:?}");
    }

    /// Issue #656 (Phase A): every version row carries its ingestion
    /// window — `valid_from` is the version's own `created_at`,
    /// `valid_to` is the superseding version's `created_at`, NULL while
    /// the version is latest.
    #[tokio::test]
    async fn page_windows_follow_supersession() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "temporal", None)
            .await
            .unwrap();

        let v1_id = store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/db.md", "we use postgres"))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        let v2_id = store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/db.md", "we use sqlite"))
            .await
            .unwrap();

        let db = rusqlite::Connection::open(tmp.path().join("db").join("memory.sqlite")).unwrap();
        let window = |id: PageId| {
            db.query_row(
                "SELECT valid_from, valid_to, created_at FROM pages WHERE id = ?1",
                rusqlite::params![id.as_bytes()],
                |r| {
                    Ok((
                        r.get::<_, Option<i64>>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .unwrap()
        };
        let (v1_from, v1_to, v1_created) = window(v1_id);
        let (v2_from, v2_to, v2_created) = window(v2_id);
        assert_eq!(v1_from, Some(v1_created), "valid_from opens at birth");
        assert_eq!(
            v1_to,
            Some(v2_created),
            "supersede closes the outgoing window at the new version's birth"
        );
        assert_eq!(v2_from, Some(v2_created));
        assert_eq!(v2_to, None, "latest version's window stays open");
    }

    /// The V62 backfill reconstructs the same page windows the write
    /// path produces: `valid_from` from each version's `created_at`,
    /// `valid_to` from the earliest superseding version, NULL for
    /// latest; successor-less retirements close at
    /// the decay marker, existing link close, or updated_at fallback.
    #[tokio::test]
    async fn v62_backfill_reconstructs_page_windows() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "backfill", None)
            .await
            .unwrap();
        for body in ["v1", "v2", "v3"] {
            store
                .writer
                .upsert_page(sample_page(ws, proj, "notes/x.md", body))
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        }
        // A successor-less retirement: decay-tombstoned, never replaced.
        let tomb_id = store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/old.md", "stale"))
            .await
            .unwrap();
        assert!(
            store
                .writer
                .soft_delete_for_decay_if_latest(
                    ws,
                    proj,
                    PagePath::new("notes/old.md").unwrap(),
                    tomb_id
                )
                .await
                .unwrap()
        );

        let mut db =
            rusqlite::Connection::open(tmp.path().join("db").join("memory.sqlite")).unwrap();
        let live: Vec<(Vec<u8>, Option<i64>, Option<i64>)> = db
            .prepare("SELECT id, valid_from, valid_to FROM pages ORDER BY created_at")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        // Three chain versions (two closed, one open) + one tombstone.
        assert_eq!(live.len(), 4);
        assert!(live[0].2.is_some() && live[1].2.is_some());
        assert!(live[2].2.is_none(), "latest stays open");
        assert!(live[3].2.is_some(), "tombstone is closed");

        // Golden equivalence: strip the windows, replay the reshaped V62 DDL
        // and the chunked boot backfill, and assert it reconstructs exactly
        // the windows the live write path produced. A tiny batch forces the
        // multi-batch resume path over this fixture.
        db.execute_batch(
            "DROP INDEX idx_pages_validity; \
             ALTER TABLE pages DROP COLUMN valid_from; \
             ALTER TABLE pages DROP COLUMN valid_to;",
        )
        .unwrap();
        db.execute_batch(include_str!(
            "../migrations/V62__page_ingestion_windows.sql"
        ))
        .unwrap();
        ops::backfill_page_windows_in_batches(&mut db, 2).unwrap();
        let backfilled: Vec<(Vec<u8>, Option<i64>, Option<i64>)> = db
            .prepare("SELECT id, valid_from, valid_to FROM pages ORDER BY created_at")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(backfilled.len(), 4);
        for (i, (live_row, back_row)) in live.iter().zip(backfilled.iter()).enumerate() {
            assert_eq!(live_row.0, back_row.0, "row {i} page id");
            assert_eq!(live_row.1, back_row.1, "row {i} valid_from");
            assert_eq!(live_row.2, back_row.2, "row {i} valid_to");
        }
    }

    /// Pre-V62 reorg/move retirements kept their instant only at link grain.
    #[test]
    fn v62_backfill_preserves_retired_link_windows() {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE pages (
                id INTEGER PRIMARY KEY, workspace_id INTEGER, project_id INTEGER,
                created_at INTEGER, updated_at INTEGER, superseded_at INTEGER,
                supersedes INTEGER, is_latest INTEGER);
             CREATE TABLE entity_page_links (page_id INTEGER, superseded_at INTEGER);
             INSERT INTO pages VALUES
                (1,1,1,100,100,NULL,NULL,0),
                (2,1,1,100,100,NULL,NULL,0),
                (3,1,1,100,150,NULL,NULL,0),
                (4,2,2,100,100,NULL,NULL,1),
                (5,1,1,100,100,350,NULL,0);
             INSERT INTO entity_page_links VALUES
                (1,300),(1,300),(2,300),(4,300),(5,100);",
        )
        .unwrap();
        db.execute_batch(include_str!(
            "../migrations/V62__page_ingestion_windows.sql"
        ))
        .unwrap();
        ops::backfill_page_windows(&mut db).unwrap();
        // Reorg and move keep [100,300); missing evidence falls back;
        // a sibling scope's live page stays open; the decay marker wins.
        for (id, expected) in [
            (1, Some(300)),
            (2, Some(300)),
            (3, Some(150)),
            (4, None),
            (5, Some(350)),
        ] {
            let window: (i64, Option<i64>) = db
                .query_row(
                    "SELECT valid_from, valid_to FROM pages WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(window, (100, expected), "page {id}");
        }
        for (instant, expected) in [(99, 0), (100, 2), (200, 2), (299, 2), (300, 0)] {
            let count: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM pages WHERE id IN (1,2)
                 AND valid_from <= ?1 AND (valid_to IS NULL OR valid_to > ?1)",
                    [instant],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, expected, "instant {instant}");
        }
    }

    /// Issue #656 acceptance: `postgres → sqlite → postgres` (+ revert).
    /// `as_of` inside the middle window returns that version via the
    /// entity stream AND via version-filtered FTS — the middle version
    /// deliberately carries no entities, so the entity leg alone would
    /// miss it. The default query path is unchanged.
    #[tokio::test]
    async fn as_of_fuses_entity_and_fts_at_t() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "temporal", None)
            .await
            .unwrap();

        let mut v1 = sample_page(ws, proj, "notes/db.md", "we use postgres");
        v1.entities = vec!["postgres".into()];
        let v1_id = store.writer.upsert_page(v1).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        let t_first = jiff::Timestamp::now().as_microsecond();
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;

        // Entity-less on purpose: only the FTS leg can find this.
        let v2_id = store
            .writer
            .upsert_page(sample_page(
                ws,
                proj,
                "notes/db.md",
                "we migrated to sqlite",
            ))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        let t_middle = jiff::Timestamp::now().as_microsecond();
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;

        let mut v3 = sample_page(ws, proj, "notes/db.md", "we moved back to postgres");
        v3.entities = vec!["postgres".into()];
        let v3_id = store.writer.upsert_page(v3).await.unwrap();
        assert_ne!(v1_id, v2_id);
        assert_ne!(v2_id, v3_id);

        // First window, entity-phrased: both streams agree on v1.
        let first = store
            .reader
            .search_pages_for_project_at(ws, proj, "postgres".into(), 10, t_first, true)
            .await
            .unwrap();
        assert_eq!(first.len(), 1, "{first:?}");
        assert_eq!(first[0].0.id, v1_id);
        let details = first[0].1.as_ref().expect("explain=true");
        assert!(details.entity_rank.is_some(), "entity leg: {details:?}");
        assert!(details.fts_rank.is_some(), "FTS leg: {details:?}");

        // Middle window, entity-less version: the FTS leg carries it.
        let middle = store
            .reader
            .search_pages_for_project_at(ws, proj, "sqlite".into(), 10, t_middle, true)
            .await
            .unwrap();
        assert_eq!(middle.len(), 1, "{middle:?}");
        assert_eq!(middle[0].0.id, v2_id);
        let details = middle[0].1.as_ref().expect("explain=true");
        assert_eq!(details.entity_rank, None, "no entities: {details:?}");
        assert!(details.fts_rank.is_some(), "FTS leg: {details:?}");

        // Middle window, retired entity: v1 is dead, v3 unborn.
        let gone = store
            .reader
            .search_pages_for_project_at(ws, proj, "postgres".into(), 10, t_middle, false)
            .await
            .unwrap();
        assert!(gone.is_empty(), "{gone:?}");

        // Default path unchanged: latest only.
        let now_default = store
            .reader
            .search_pages_for_project(ws, proj, "postgres".into(), 10, None)
            .await
            .unwrap();
        assert_eq!(now_default.len(), 1);
        assert_eq!(now_default[0].id, v3_id);
        let sqlite_default = store
            .reader
            .search_pages_for_project(ws, proj, "sqlite".into(), 10, None)
            .await
            .unwrap();
        assert!(sqlite_default.is_empty(), "{sqlite_default:?}");
    }

    /// V58-style control at page grain: the decay retire path closes
    /// the page window in the same transaction, so `as_of` after the
    /// eviction cannot resurrect the tombstone. Reopening the window
    /// (the bug V58 repaired at link grain) makes the same query find
    /// it again — proving the close is what holds the guarantee.
    #[tokio::test]
    async fn decay_close_keeps_as_of_from_resurrecting() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "temporal", None)
            .await
            .unwrap();

        let mut page = sample_page(ws, proj, "notes/legacy.md", "legacy token alpha");
        page.entities = vec!["alpha".into()];
        let page_id = store.writer.upsert_page(page).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        assert!(
            store
                .writer
                .soft_delete_for_decay_if_latest(
                    ws,
                    proj,
                    PagePath::new("notes/legacy.md").unwrap(),
                    page_id
                )
                .await
                .unwrap()
        );
        let after = jiff::Timestamp::now().as_microsecond();

        let db = rusqlite::Connection::open(tmp.path().join("db").join("memory.sqlite")).unwrap();
        let valid_to: Option<i64> = db
            .query_row(
                "SELECT valid_to FROM pages WHERE id = ?1",
                rusqlite::params![page_id.as_bytes()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(valid_to.is_some(), "retire path must close the page window");

        let buried = store
            .reader
            .search_pages_for_project_at(ws, proj, "alpha".into(), 10, after, false)
            .await
            .unwrap();
        assert!(buried.is_empty(), "{buried:?}");

        // Control: the V58-class bug (window left open) resurrects it.
        db.execute(
            "UPDATE pages SET valid_to = NULL WHERE id = ?1",
            rusqlite::params![page_id.as_bytes()],
        )
        .unwrap();
        let resurrected = store
            .reader
            .search_pages_for_project_at(ws, proj, "alpha".into(), 10, after, false)
            .await
            .unwrap();
        assert_eq!(resurrected.len(), 1, "open window must answer again");
        assert_eq!(resurrected[0].0.id, page_id);
    }

    /// Deletion stays deletion: a removed page leaves no rows behind,
    /// so `as_of` has nothing to return — the timeline does not survive
    /// an explicit delete (docs/temporal.md).
    #[tokio::test]
    async fn purge_destroys_page_windows() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "temporal", None)
            .await
            .unwrap();

        let mut page = sample_page(ws, proj, "notes/gone.md", "ephemeral token beta");
        page.entities = vec!["beta".into()];
        store.writer.upsert_page(page).await.unwrap();
        let before = jiff::Timestamp::now().as_microsecond();
        let found = store
            .reader
            .search_pages_for_project_at(ws, proj, "beta".into(), 10, before, false)
            .await
            .unwrap();
        assert_eq!(found.len(), 1);

        store
            .writer
            .delete_page(ws, proj, PagePath::new("notes/gone.md").unwrap(), None)
            .await
            .unwrap();
        let after = jiff::Timestamp::now().as_microsecond();
        for instant in [before, after] {
            let hits = store
                .reader
                .search_pages_for_project_at(ws, proj, "beta".into(), 10, instant, false)
                .await
                .unwrap();
            assert!(hits.is_empty(), "t={instant}: {hits:?}");
        }
    }

    /// End to end: a page written with only `tags` (no explicit
    /// `entities`) — the shape of essentially every page on a mature
    /// store — has no entity index until the one-shot startup backfill
    /// runs, after which both the entity retrieval stream and `as_of`
    /// find it. This is the fix that made `as_of` do anything on a real
    /// deployment (docs/temporal.md).
    #[tokio::test]
    async fn startup_backfill_lets_as_of_find_tag_only_pages() {
        let tmp = TempDir::new().unwrap();
        let created;
        let (ws, proj, page_id) = {
            let store = Store::open(tmp.path()).unwrap();
            let ws = store
                .writer
                .get_or_create_workspace("default")
                .await
                .unwrap();
            let proj = store
                .writer
                .get_or_create_project(ws, "temporal", None)
                .await
                .unwrap();

            let mut p = sample_page(ws, proj, "concepts/writer.md", "the writer actor");
            p.frontmatter_json = serde_json::json!({"tags": ["SQLite"]});
            p.entities = Vec::new();
            let id = store.writer.upsert_page(p).await.unwrap();

            // Nothing in the entity index yet — the pre-fix state.
            let none = store
                .reader
                .entity_hits_for_project(ws, proj, "sqlite", 10, None)
                .await
                .unwrap();
            assert!(none.is_empty(), "no entities before backfill: {none:?}");
            created = jiff::Timestamp::now().as_microsecond();
            (ws, proj, id)
            // `store` drops here: the writer thread joins and the WAL flushes.
        };

        // Reopen: `Store::open` runs the one-shot entity backfill.
        let store = Store::open(tmp.path()).unwrap();

        let now = store
            .reader
            .entity_hits_for_project(ws, proj, "sqlite", 10, None)
            .await
            .unwrap();
        assert_eq!(now.len(), 1, "backfill populated the entity index: {now:?}");
        assert_eq!(now[0].hit.id, page_id);

        // `as_of` an instant after the page was written finds it too — the
        // window opened at the version's creation.
        let later = store
            .reader
            .entity_hits_for_project_at(ws, proj, "sqlite", 10, None, Some(created + 1), false)
            .await
            .unwrap();
        assert_eq!(later.len(), 1, "{later:?}");
        assert_eq!(later[0].hit.id, page_id);
    }

    /// Post-audit regression: retirement WITHOUT a successor (a decay
    /// tombstone) closes the entity-link window too — `as_of` instants
    /// after retirement must not resurrect the page.
    #[tokio::test]
    async fn decay_tombstone_closes_the_entity_window() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "t", None)
            .await
            .unwrap();
        let mut page = sample_page(ws, proj, "notes/old.md", "we use postgres");
        page.entities = vec!["postgres".into()];
        let id = store.writer.upsert_page(page).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let retired_at = jiff::Timestamp::now().as_microsecond();
        store
            .writer
            .soft_delete_for_decay_if_latest(
                ws,
                proj,
                ai_memory_core::PagePath::new("notes/old.md").unwrap(),
                id,
            )
            .await
            .unwrap();

        // Before retirement: visible.
        let before = store
            .reader
            .entity_hits_for_project_at(
                ws,
                proj,
                "postgres",
                10,
                None,
                Some(retired_at - 1000),
                false,
            )
            .await
            .unwrap();
        assert_eq!(before.len(), 1, "{before:?}");
        // After retirement: gone.
        let after = store
            .reader
            .entity_hits_for_project_at(
                ws,
                proj,
                "postgres",
                10,
                None,
                Some(jiff::Timestamp::now().as_microsecond()),
                false,
            )
            .await
            .unwrap();
        assert!(after.is_empty(), "retired page resurrected: {after:?}");
    }

    /// The windows themselves: insert opens at the version's
    /// `created_at`; supersession closes the old version's links.
    #[tokio::test]
    async fn supersession_closes_the_entity_link_window() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "temporal2", None)
            .await
            .unwrap();
        let mut v1 = sample_page(ws, proj, "notes/x.md", "v1");
        v1.entities = vec!["thing".into()];
        let v1_id = store.writer.upsert_page(v1).await.unwrap();
        let mut v2 = sample_page(ws, proj, "notes/x.md", "v2");
        v2.entities = vec!["thing".into()];
        store.writer.upsert_page(v2).await.unwrap();

        let db = rusqlite::Connection::open(tmp.path().join("db").join("memory.sqlite")).unwrap();
        let rows: Vec<(Vec<u8>, i64, Option<i64>)> = db
            .prepare(
                "SELECT page_id, valid_from, superseded_at FROM entity_page_links \
                 ORDER BY valid_from",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].0, v1_id.as_bytes().to_vec());
        assert!(
            rows[0].2.is_some(),
            "superseded version's window must be closed"
        );
        assert!(rows[1].2.is_none(), "latest version's window stays open");
        assert!(
            rows[0].2.unwrap() >= rows[0].1,
            "window must not be inverted"
        );
    }

    /// The V56 backfill reconstructs the same windows the write path
    /// produces: `valid_from` from each version's `created_at`,
    /// `superseded_at` from the superseding version, NULL for latest.
    #[tokio::test]
    async fn v56_backfill_reconstructs_the_windows() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "backfill", None)
            .await
            .unwrap();
        for body in ["v1", "v2", "v3"] {
            let mut page = sample_page(ws, proj, "notes/x.md", body);
            page.entities = vec!["thing".into()];
            store.writer.upsert_page(page).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        }

        let db = rusqlite::Connection::open(tmp.path().join("db").join("memory.sqlite")).unwrap();
        let live: Vec<(Vec<u8>, Option<i64>, Option<i64>)> = db
            .prepare(
                "SELECT page_id, valid_from, superseded_at FROM entity_page_links \
                 ORDER BY valid_from",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(live.len(), 3);

        // Fabricate the pre-V56 state, then replay the migration's
        // backfill statements.
        db.execute(
            "UPDATE entity_page_links SET valid_from = NULL, superseded_at = NULL",
            [],
        )
        .unwrap();
        db.execute_batch(
            "UPDATE entity_page_links \
             SET valid_from = (SELECT p.created_at FROM pages p WHERE p.id = page_id); \
             UPDATE entity_page_links \
             SET superseded_at = ( \
                 SELECT p2.created_at FROM pages p2 WHERE p2.supersedes = page_id \
             ) \
             WHERE page_id IN (SELECT id FROM pages WHERE is_latest = 0);",
        )
        .unwrap();
        let backfilled: Vec<(Vec<u8>, Option<i64>, Option<i64>)> = db
            .prepare(
                "SELECT page_id, valid_from, superseded_at FROM entity_page_links \
                 ORDER BY valid_from",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        // Same shape: two closed windows, one open; same version order.
        assert_eq!(backfilled.len(), 3);
        for (i, (live_row, back_row)) in live.iter().zip(backfilled.iter()).enumerate() {
            assert_eq!(live_row.0, back_row.0, "row {i} page id");
            assert_eq!(
                live_row.2.is_some(),
                back_row.2.is_some(),
                "row {i} open/closed"
            );
            assert_eq!(back_row.1, {
                let created: i64 = db
                    .query_row(
                        "SELECT created_at FROM pages WHERE id = ?1",
                        rusqlite::params![back_row.0],
                        |r| r.get(0),
                    )
                    .unwrap();
                Some(created)
            });
        }
    }

    /// Item 7 truthfulness: "missing embeddings" counts only pages a
    /// backfill can act on; empty-body pages are reported apart instead
    /// of inflating the actionable number forever.
    #[tokio::test]
    async fn missing_embeddings_excludes_unembeddable_pages() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "s", None)
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/real.md", "actual content"))
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/empty.md", "   "))
            .await
            .unwrap();
        let derived = store.reader.derived_index_status().await.unwrap();
        assert_eq!(derived.latest_pages_missing_embeddings, 1, "{derived:?}");
        assert_eq!(derived.latest_pages_unembeddable, 1, "{derived:?}");
    }

    /// A model swap must not read as a covered index: with the configured
    /// `(provider, model, dim)` triple, a latest page whose only vector is
    /// from another triple counts as missing, while the historical `None`
    /// count (no vector at all) is unchanged.
    #[tokio::test]
    async fn missing_embeddings_counted_against_configured_triple() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "s", None)
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/stale.md", "body a"))
            .await
            .unwrap();

        let db = rusqlite::Connection::open(tmp.path().join("db").join("memory.sqlite")).unwrap();
        let insert_embedding = |path: &str, provider: &str, model: &str, dim: u32| {
            let page_id: Vec<u8> = db
                .query_row(
                    "SELECT id FROM pages WHERE path = ?1 AND is_latest = 1",
                    [path],
                    |r| r.get(0),
                )
                .unwrap();
            db.execute(
                "INSERT INTO page_embeddings (page_id, vector, provider, model, dim, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 0) \
                 ON CONFLICT(page_id) DO UPDATE SET \
                     vector = excluded.vector, provider = excluded.provider, \
                     model = excluded.model, dim = excluded.dim, \
                     created_at = excluded.created_at",
                rusqlite::params![
                    page_id,
                    crate::f32_vec_to_bytes(&vec![0.5f32; dim as usize]),
                    provider,
                    model,
                    dim,
                ],
            )
            .unwrap();
        };
        // One latest page whose only vector is triple A.
        let triple_a = ("prov-a".to_string(), "model-a".to_string(), 8);
        let triple_b = ("prov-b".to_string(), "model-b".to_string(), 16);
        insert_embedding("notes/stale.md", "prov-a", "model-a", 8);

        // Historical behaviour: the page carries a vector, so nothing is
        // missing.
        let derived = store.reader.derived_index_status().await.unwrap();
        assert_eq!(derived.latest_pages_missing_embeddings, 0, "{derived:?}");

        // Configured triple A: the page is covered by its own vector.
        let derived = store
            .reader
            .derived_index_status_for_embedding(triple_a.clone())
            .await
            .unwrap();
        assert_eq!(derived.latest_pages_missing_embeddings, 0, "{derived:?}");

        // Configured triple B: the same page now counts as missing — its
        // only vector is stale for the model in use.
        let derived = store
            .reader
            .derived_index_status_for_embedding(triple_b.clone())
            .await
            .unwrap();
        assert_eq!(derived.latest_pages_missing_embeddings, 1, "{derived:?}");

        // A second page under triple B only: each configured triple then
        // sees exactly the page holding the other triple's vector, and a
        // page covered by its own triple never counts.
        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/fresh.md", "body b"))
            .await
            .unwrap();
        insert_embedding("notes/fresh.md", "prov-b", "model-b", 16);
        let derived = store
            .reader
            .derived_index_status_for_embedding(triple_a.clone())
            .await
            .unwrap();
        assert_eq!(derived.latest_pages_missing_embeddings, 1, "{derived:?}");
        let derived = store
            .reader
            .derived_index_status_for_embedding(triple_b.clone())
            .await
            .unwrap();
        assert_eq!(derived.latest_pages_missing_embeddings, 1, "{derived:?}");
        let derived = store.reader.derived_index_status().await.unwrap();
        assert_eq!(derived.latest_pages_missing_embeddings, 0, "{derived:?}");
    }

    /// A vector on a superseded page version is history vector search never
    /// reads. Each triple reports its latest-page rows apart from all stored
    /// rows, so a health check can warn only about vectors a re-embed would
    /// replace (#3019).
    #[tokio::test]
    async fn embedding_triples_count_latest_page_rows_apart() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "s", None)
            .await
            .unwrap();
        let db = rusqlite::Connection::open(tmp.path().join("db").join("memory.sqlite")).unwrap();
        let embed_latest = |path: &str, provider: &str, model: &str| {
            db.execute(
                "INSERT INTO page_embeddings (page_id, vector, provider, model, dim, created_at) \
                 SELECT id, ?2, ?3, ?4, 8, 0 FROM pages WHERE path = ?1 AND is_latest = 1",
                rusqlite::params![path, crate::f32_vec_to_bytes(&[0.5f32; 8]), provider, model],
            )
            .unwrap();
        };

        // Version 1 embedded under the old model, then superseded by
        // version 2, which carries the configured model's vector.
        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/a.md", "v1"))
            .await
            .unwrap();
        embed_latest("notes/a.md", "old", "old-model");
        store
            .writer
            .upsert_page(sample_page(ws, proj, "notes/a.md", "v2"))
            .await
            .unwrap();
        embed_latest("notes/a.md", "new", "new-model");

        let derived = store.reader.derived_index_status().await.unwrap();
        let by_model = |model: &str| {
            derived
                .embedding_triples
                .iter()
                .find(|t| t.model == model)
                .map(|t| (t.count, t.latest_count))
        };
        assert_eq!(by_model("old-model"), Some((1, 0)), "{derived:?}");
        assert_eq!(by_model("new-model"), Some((1, 1)), "{derived:?}");
    }

    /// Typed edges surface in the derived status by relation.
    #[tokio::test]
    async fn typed_links_are_counted_by_relation() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "s", None)
            .await
            .unwrap();
        let mut page = sample_page(ws, proj, "notes/a.md", "body");
        page.links = vec![
            ai_memory_core::LinkTarget {
                workspace: None,
                project: None,
                path: ai_memory_core::PagePath::new("notes/b.md").unwrap(),
                relation: Some(ai_memory_core::Relation::Fixes),
            },
            ai_memory_core::LinkTarget {
                workspace: None,
                project: None,
                path: ai_memory_core::PagePath::new("notes/c.md").unwrap(),
                relation: None,
            },
        ];
        store.writer.upsert_page(page).await.unwrap();
        let derived = store.reader.derived_index_status().await.unwrap();
        assert_eq!(
            derived.typed_links_from_latest_pages,
            vec![("fixes".to_string(), 1)],
            "{derived:?}"
        );
    }

    #[tokio::test]
    async fn entity_stream_finds_and_weights_pages() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "entities", None)
            .await
            .unwrap();

        let with_entities = |path: &str, body: &str, entities: Vec<&str>| {
            let mut page = sample_page(ws, proj, path, body);
            page.entities = entities.into_iter().map(str::to_string).collect();
            page
        };
        // `turbopuffer` is rare (one page); `sqlite` is common (three).
        store
            .writer
            .upsert_page(with_entities(
                "rare.md",
                "no query words in this body at all",
                vec!["turbopuffer", "sqlite"],
            ))
            .await
            .unwrap();
        for path in ["common1.md", "common2.md"] {
            store
                .writer
                .upsert_page(with_entities(path, "unrelated prose", vec!["sqlite"]))
                .await
                .unwrap();
        }
        store
            .writer
            .upsert_page(with_entities(
                "delimiters.md",
                "more unrelated prose",
                vec!["writer-actor", "queue_worker", "comma, entity"],
            ))
            .await
            .unwrap();

        // A query naming the entity finds the page whose body lacks the term.
        let hits = store
            .reader
            .entity_hits_for_project(ws, proj, "how do we use Turbopuffer?", 10, None)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].hit.path.as_str(), "rare.md");
        assert_eq!(hits[0].matched, vec!["turbopuffer".to_string()]);

        let delimiter_hits = store
            .reader
            .entity_hits_for_project(ws, proj, "actor worker comma", 10, None)
            .await
            .unwrap();
        let delimiter_hit = delimiter_hits
            .iter()
            .find(|hit| hit.hit.path.as_str() == "delimiters.md")
            .expect("word prefixes after hyphen and underscore must match");
        assert_eq!(
            delimiter_hit.matched,
            vec![
                "comma, entity".to_string(),
                "queue_worker".to_string(),
                "writer-actor".to_string(),
            ],
            "explain names must preserve commas and sort deterministically",
        );

        // Inverse frequency: the page carrying the rare entity outranks
        // pages carrying only the common one.
        let hits = store
            .reader
            .entity_hits_for_project(ws, proj, "turbopuffer sqlite", 10, None)
            .await
            .unwrap();
        assert_eq!(hits.len(), 3, "{hits:?}");
        assert_eq!(hits[0].hit.path.as_str(), "rare.md");
        assert!(
            hits[0].weight > hits[1].weight,
            "rare entity must weigh more: {:?}",
            hits.iter()
                .map(|h| (h.hit.path.as_str(), h.weight))
                .collect::<Vec<_>>(),
        );

        // Prefix matching, and short tokens are ignored as noise.
        assert_eq!(
            store
                .reader
                .entity_hits_for_project(ws, proj, "turbopuff", 10, None)
                .await
                .unwrap()
                .len(),
            1,
            "prefix should match the entity",
        );
        assert!(
            store
                .reader
                .entity_hits_for_project(ws, proj, "a of", 10, None)
                .await
                .unwrap()
                .is_empty(),
            "sub-3-char tokens must not match",
        );

        // Hybrid search surfaces the entity-only hit and explains it.
        let explained = store
            .reader
            .hybrid_search_explained(
                ws,
                proj,
                "turbopuffer".into(),
                None,
                String::new(),
                String::new(),
                0,
                10,
                None,
                false,
            )
            .await
            .unwrap();
        let (hit, explain) = explained
            .iter()
            .find(|(h, _)| h.path.as_str() == "rare.md")
            .expect("entity stream must feed hybrid search");
        assert_eq!(explain.entity_rank, Some(1));
        assert!(explain.entity_weight.is_some_and(|weight| weight > 0.0));
        assert_eq!(explain.matched_entities, vec!["turbopuffer".to_string()]);
        assert!(explain.rrf.entity > 0.0);
        assert!(
            (explain.fused
                - (explain.rrf.fts + explain.rrf.entity + explain.rrf.vector + explain.rrf.graph))
                .abs()
                < f64::EPSILON,
            "fused score must include the entity stream: {explain:?}",
        );
        assert!(
            explain.fts_rank.is_none(),
            "the body has no query term, so FTS must miss it",
        );
        // `rank` is the fused score after the bounded authority multiplier,
        // so it tracks `fused` only up to that factor — which is exactly why
        // the explain reports the factor alongside it.
        let authority = explain.authority.unwrap_or(1.0);
        assert!((hit.rank + explain.fused * authority).abs() < 1e-12);

        // Rewriting the page replaces the latest version's entity set.
        store
            .writer
            .upsert_page(with_entities("rare.md", "rewritten body", vec!["lancedb"]))
            .await
            .unwrap();
        assert!(
            store
                .reader
                .entity_hits_for_project(ws, proj, "turbopuffer", 10, None)
                .await
                .unwrap()
                .is_empty(),
            "a rewrite must drop the old entity links",
        );
        assert_eq!(
            store
                .reader
                .entity_hits_for_project(ws, proj, "lancedb", 10, None)
                .await
                .unwrap()
                .len(),
            1,
        );

        let mut expired = with_entities("expired.md", "historical prose", vec!["lancedb"]);
        expired.expires_at = Some("2000-01-01T00:00:00Z".parse().unwrap());
        store.writer.upsert_page(expired).await.unwrap();
        let current_only = store
            .reader
            .entity_hits_for_project(ws, proj, "lancedb", usize::MAX, None)
            .await
            .unwrap();
        assert_eq!(current_only.len(), 1, "expired entity pages stay hidden");
        assert_eq!(
            current_only[0].weight, 1.0,
            "expired pages must not dilute inverse-frequency weighting"
        );

        // A project with no declared entities contributes nothing.
        let bare = store
            .writer
            .get_or_create_project(ws, "bare", None)
            .await
            .unwrap();
        store
            .writer
            .upsert_page(sample_page(ws, bare, "plain.md", "sqlite and turbopuffer"))
            .await
            .unwrap();
        assert!(
            store
                .reader
                .entity_hits_for_project(ws, bare, "turbopuffer", 10, None)
                .await
                .unwrap()
                .is_empty(),
            "no entities declared → the stream stays silent",
        );

        let decoy = store
            .writer
            .get_or_create_project(ws, "decoy", None)
            .await
            .unwrap();
        let mut decoy_page = sample_page(ws, decoy, "private.md", "unrelated");
        decoy_page.entities = vec!["lancedb".into()];
        store.writer.upsert_page(decoy_page).await.unwrap();
        let scoped = store
            .reader
            .entity_hits_for_project(ws, proj, "lancedb", 10, None)
            .await
            .unwrap();
        assert!(
            scoped
                .iter()
                .all(|hit| hit.hit.path.as_str() != "private.md"),
            "entity retrieval must not leak a sibling project's pages"
        );

        store
            .writer
            .delete_page(ws, proj, PagePath::new("delimiters.md").unwrap(), None)
            .await
            .unwrap();
        let conn = Connection::open(store.db_path()).unwrap();
        let deleted_entities: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM entities \
                 WHERE workspace_id = ?1 AND project_id = ?2 \
                   AND name IN ('writer-actor', 'queue_worker', 'comma, entity')",
                params![ws.as_bytes(), proj.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            deleted_entities, 0,
            "deleting every page version must remove unlinked derived entities"
        );
    }
}

// Integration tests compile into this crate's test harness instead of a
// separate binary: every test binary is another link and, on macOS and
// Windows, another first-run malware scan. They still exercise only the
// public API; `extern crate self` lets them keep addressing it by crate name.
#[cfg(test)]
extern crate self as ai_memory_store;
#[cfg(test)]
#[path = "../tests/suite/mod.rs"]
mod integration;
