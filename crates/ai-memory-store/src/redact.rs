//! Re-apply the current sanitizer to text that is already stored (#3279).
//!
//! The sanitizer runs once, on the way in, so a rule added later never
//! reaches rows captured before it existed. This module walks the stored text
//! columns in `rowid` batches, scrubs each value with the sanitizer it is
//! handed, and (in apply mode) rewrites the rows where the scrub added a
//! redaction. The design and its boundaries are in
//! `docs/design-redact-stored.md`.
//!
//! One batch is one transaction on the writer connection: the scan, the
//! scrub and the update see the same rows, and the FTS triggers plus the CJK
//! re-index commit with them (invariant #3). A preview runs the same scan on
//! a reader connection and writes nothing.
//!
//! Live wiki pages are scanned here but never rewritten here: the markdown
//! file is their source of truth, so the caller rewrites them through the
//! wiki. Superseded page versions and the detached rows of hook event ledgers
//! have no file behind them and are rewritten in place.

use std::collections::BTreeMap;

use ai_memory_core::{PageId, ProjectId, Sanitizer, WorkspaceId};
use rusqlite::{Connection, OptionalExtension, ToSql, params};
use sha2::{Digest, Sha256};

use crate::StoreResult;

/// Rows a batch reads by default. Small enough that a capture queued behind
/// an apply batch waits milliseconds, large enough that a preview of a big
/// store does not spend its time on round trips.
pub const REDACT_BATCH_ROWS: u32 = 256;

/// A store [`redact_stored_batch`] can walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RedactTable {
    /// `observations.title`, `body`, `extension` and `file_path`.
    Observations,
    /// `handoffs.summary`, its three JSON list columns and `cwd`.
    Handoffs,
    /// `agent_messages.subject`, `body` and `evidence`.
    AgentMessages,
    /// `workstream_events.content` and `metadata_json`.
    WorkstreamEvents,
    /// `workstreams.cwd`.
    Workstreams,
    /// `sessions.display_name` and `cwd`.
    Sessions,
    /// `retrieval_history.query`, `notice` and `filters`.
    RetrievalHistory,
    /// `retrieval_history_hits.explanation`.
    RetrievalHistoryHits,
    /// `query_page_signals.query_text`.
    QueryPageSignals,
    /// `audit_log.detail`. Rows without a project are reached only by a run
    /// over every project.
    AuditLog,
    /// `profile_candidates.statement`, `quote` and `applies_to`. A matching
    /// candidate is deleted: its `topic_key` is the statement's own words, so
    /// a rewritten row would keep the credential's.
    ProfileCandidates,
    /// `auto_improve_runs.summary`, `warnings_json`,
    /// `rejected_candidates_json` and `config_json`, whose eval results
    /// carry eval command output.
    AutoImproveRuns,
    /// The text of every auto-improve proposal, pending or decided. The
    /// caller re-renders a pending proposal's sidecar file from the row.
    AutoImproveProposals,
    /// `auto_improve_proposal_events.detail_json`.
    AutoImproveProposalEvents,
    /// `auto_improve_rejections.reason`, `summary` and `evidence_json`.
    AutoImproveRejections,
    /// `auto_improve_scheduler_claims.last_error`.
    AutoImproveSchedulerClaims,
    /// `session_consolidation_jobs.last_error`.
    SessionConsolidationJobs,
    /// `consolidation_chunk_progress.extraction_json`, a resume cache.
    ConsolidationChunkProgress,
    /// `bootstrap_chunk_progress.pages_json` and `rationale`, a resume cache
    /// with no project. Reached only by a run over every project.
    BootstrapChunkProgress,
    /// `page_feedback.reason`.
    PageFeedback,
    /// `page_embed_failures.detail`.
    PageEmbedFailures,
    /// Live, non-ledger page rows. Scan only: the caller rewrites these
    /// through the wiki, because the file on disk is their source of truth.
    LivePages,
    /// Superseded page versions plus the detached live rows of hook event
    /// ledgers. Rewritten in place.
    PageHistory,
    /// `entities.name`. A matching entity is deleted, not renamed: it is
    /// derived from page text, and a renamed one could collide with another
    /// on the project's unique name.
    Entities,
}

impl RedactTable {
    /// Every store but pages and entities, in the order an apply run
    /// rewrites them: before any page, so a consolidation running meanwhile
    /// cannot rebuild a page from text that still holds the value.
    pub const RAW_HISTORY: [Self; 21] = [
        Self::Observations,
        Self::Handoffs,
        Self::AgentMessages,
        Self::WorkstreamEvents,
        Self::Workstreams,
        Self::Sessions,
        Self::RetrievalHistory,
        Self::RetrievalHistoryHits,
        Self::QueryPageSignals,
        Self::AuditLog,
        Self::ProfileCandidates,
        Self::AutoImproveRuns,
        Self::AutoImproveProposals,
        Self::AutoImproveProposalEvents,
        Self::AutoImproveRejections,
        Self::AutoImproveSchedulerClaims,
        Self::SessionConsolidationJobs,
        Self::ConsolidationChunkProgress,
        Self::BootstrapChunkProgress,
        Self::PageFeedback,
        Self::PageEmbedFailures,
    ];

    /// Derived from page text, so walked after the pages.
    pub const AFTER_PAGES: [Self; 1] = [Self::Entities];

    /// Every store, in walk order.
    #[must_use]
    pub fn all() -> Vec<Self> {
        let mut all = Self::RAW_HISTORY.to_vec();
        all.extend([Self::LivePages, Self::PageHistory]);
        all.extend(Self::AFTER_PAGES);
        all
    }

    /// Stable wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observations => "observations",
            Self::Handoffs => "handoffs",
            Self::AgentMessages => "agent_messages",
            Self::WorkstreamEvents => "workstream_events",
            Self::Workstreams => "workstreams",
            Self::Sessions => "sessions",
            Self::RetrievalHistory => "retrieval_history",
            Self::RetrievalHistoryHits => "retrieval_history_hits",
            Self::QueryPageSignals => "query_page_signals",
            Self::AuditLog => "audit_log",
            Self::ProfileCandidates => "profile_candidates",
            Self::AutoImproveRuns => "auto_improve_runs",
            Self::AutoImproveProposals => "auto_improve_proposals",
            Self::AutoImproveProposalEvents => "auto_improve_proposal_events",
            Self::AutoImproveRejections => "auto_improve_rejections",
            Self::AutoImproveSchedulerClaims => "auto_improve_scheduler_claims",
            Self::SessionConsolidationJobs => "session_consolidation_jobs",
            Self::ConsolidationChunkProgress => "consolidation_chunk_progress",
            Self::BootstrapChunkProgress => "bootstrap_chunk_progress",
            Self::PageFeedback => "page_feedback",
            Self::PageEmbedFailures => "page_embed_failures",
            Self::LivePages => "live_pages",
            Self::PageHistory => "page_history",
            Self::Entities => "entities",
        }
    }

    fn spec(self) -> &'static Spec {
        match self {
            Self::Observations => &OBSERVATIONS,
            Self::Handoffs => &HANDOFFS,
            Self::AgentMessages => &AGENT_MESSAGES,
            Self::WorkstreamEvents => &WORKSTREAM_EVENTS,
            Self::Workstreams => &WORKSTREAMS,
            Self::Sessions => &SESSIONS,
            Self::RetrievalHistory => &RETRIEVAL_HISTORY,
            Self::RetrievalHistoryHits => &RETRIEVAL_HISTORY_HITS,
            Self::QueryPageSignals => &QUERY_PAGE_SIGNALS,
            Self::AuditLog => &AUDIT_LOG,
            Self::ProfileCandidates => &PROFILE_CANDIDATES,
            Self::AutoImproveRuns => &AUTO_IMPROVE_RUNS,
            Self::AutoImproveProposals => &AUTO_IMPROVE_PROPOSALS,
            Self::AutoImproveProposalEvents => &AUTO_IMPROVE_PROPOSAL_EVENTS,
            Self::AutoImproveRejections => &AUTO_IMPROVE_REJECTIONS,
            Self::AutoImproveSchedulerClaims => &AUTO_IMPROVE_SCHEDULER_CLAIMS,
            Self::SessionConsolidationJobs => &SESSION_CONSOLIDATION_JOBS,
            Self::ConsolidationChunkProgress => &CONSOLIDATION_CHUNK_PROGRESS,
            Self::BootstrapChunkProgress => &BOOTSTRAP_CHUNK_PROGRESS,
            Self::PageFeedback => &PAGE_FEEDBACK,
            Self::PageEmbedFailures => &PAGE_EMBED_FAILURES,
            Self::LivePages => &LIVE_PAGES,
            Self::PageHistory => &PAGE_HISTORY,
            Self::Entities => &ENTITIES,
        }
    }
}

/// `(table, column)` for every stored column a walk scrubs. The schema
/// contract test checks this, together with
/// [`crate::REDACT_EXCLUDED_COLUMNS`], against every text column of the
/// migrated database.
#[must_use]
pub fn redact_covered_columns() -> Vec<(&'static str, &'static str)> {
    let mut out: Vec<(&'static str, &'static str)> = RedactTable::all()
        .into_iter()
        .flat_map(|table| {
            let spec = table.spec();
            spec.columns.iter().map(move |c| (spec.table, c.name()))
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// How a column's stored text is scrubbed.
#[derive(Clone, Copy)]
enum Column {
    /// Free text: [`Sanitizer::scrub`].
    Text(&'static str),
    /// A JSON document: [`Sanitizer::scrub_json`] on the parsed value, so a
    /// key-and-value rule sees the pair. Text that does not parse is scrubbed
    /// as text.
    Json(&'static str),
}

impl Column {
    const fn name(self) -> &'static str {
        match self {
            Self::Text(name) | Self::Json(name) => name,
        }
    }
}

/// How a row's location is rendered in the report.
#[derive(Clone, Copy)]
enum Record {
    /// A UUID blob (session, handoff, message or workstream id).
    Uuid,
    /// Plain text: a page path or a row number. Never stored prose.
    Text,
}

/// How a walk pages through a table and addresses a row it rewrites.
#[derive(Clone, Copy)]
enum Key {
    /// By `rowid`, resuming after the last one read.
    Rowid,
    /// A `WITHOUT ROWID` table: by its primary key columns, paged by offset
    /// in key order. A rewrite never changes the key, so the order is stable
    /// within a run; rows inserted between batches can shift it, which the
    /// verification scan after an apply reports.
    Columns(&'static [&'static str]),
}

/// What a matching row becomes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OnMatch {
    /// Its changed columns are rewritten.
    Rewrite,
    /// It is deleted: a derived row that is of no use redacted.
    Delete,
}

/// One table's walk. Every SQL fragment is a constant: nothing here is built
/// from caller input.
struct Spec {
    table: &'static str,
    from: &'static str,
    /// Owning workspace and project; `NULL` for a row with no project.
    workspace: &'static str,
    project: &'static str,
    record: &'static str,
    record_kind: Record,
    /// Must reference `?3` (workspace) and `?4` (project).
    scope: &'static str,
    /// Extra row filter, always applied.
    filter: Option<&'static str>,
    key: Key,
    columns: &'static [Column],
    /// A column holding the SHA-256 of the column at this index.
    sha: Option<(usize, &'static str)>,
    on_match: OnMatch,
    pages: bool,
    /// The columns hold a lowercased, whitespace-collapsed copy of captured
    /// text, so an exact value is also matched in that form.
    folded: bool,
}

const ROW_SCOPE: &str = "t.workspace_id = ?3 AND t.project_id = ?4";

const fn spec(
    table: &'static str,
    record: &'static str,
    record_kind: Record,
    columns: &'static [Column],
) -> Spec {
    Spec {
        table,
        from: table,
        workspace: "t.workspace_id",
        project: "t.project_id",
        record,
        record_kind,
        scope: ROW_SCOPE,
        filter: None,
        key: Key::Rowid,
        columns,
        sha: None,
        on_match: OnMatch::Rewrite,
        pages: false,
        folded: false,
    }
}

/// The `from` of a table aliased `t`.
macro_rules! aliased {
    ($table:literal) => {
        concat!($table, " t")
    };
}

const OBSERVATIONS: Spec = Spec {
    from: aliased!("observations"),
    ..spec(
        "observations",
        "t.session_id",
        Record::Uuid,
        // `title` and `body` stay first: the CJK re-index keys on them.
        &[
            Column::Text("title"),
            Column::Text("body"),
            Column::Json("extension"),
            Column::Text("file_path"),
        ],
    )
};

const HANDOFFS: Spec = Spec {
    from: aliased!("handoffs"),
    ..spec(
        "handoffs",
        "t.id",
        Record::Uuid,
        &[
            Column::Text("summary"),
            Column::Json("open_questions"),
            Column::Json("next_steps"),
            Column::Json("files_touched"),
            Column::Text("cwd"),
        ],
    )
};

/// A message belongs to both ends: a project's scope covers its inbox and
/// its outbox, the same two views `memory_message_list` gives it.
const AGENT_MESSAGES: Spec = Spec {
    from: aliased!("agent_messages"),
    workspace: "t.to_workspace_id",
    project: "t.to_project_id",
    scope: "((t.to_workspace_id = ?3 AND t.to_project_id = ?4) \
             OR (t.from_workspace_id = ?3 AND t.from_project_id = ?4))",
    ..spec(
        "agent_messages",
        "t.id",
        Record::Uuid,
        &[
            Column::Text("subject"),
            Column::Text("body"),
            Column::Text("evidence"),
        ],
    )
};

const WORKSTREAM_EVENTS: Spec = Spec {
    from: "workstream_events t JOIN workstreams w ON w.id = t.workstream_id",
    workspace: "w.workspace_id",
    project: "w.project_id",
    scope: "w.workspace_id = ?3 AND w.project_id = ?4",
    ..spec(
        "workstream_events",
        "t.workstream_id",
        Record::Uuid,
        &[Column::Text("content"), Column::Json("metadata_json")],
    )
};

const WORKSTREAMS: Spec = Spec {
    from: aliased!("workstreams"),
    ..spec("workstreams", "t.id", Record::Uuid, &[Column::Text("cwd")])
};

const SESSIONS: Spec = Spec {
    from: aliased!("sessions"),
    ..spec(
        "sessions",
        "t.id",
        Record::Uuid,
        &[Column::Text("display_name"), Column::Text("cwd")],
    )
};

const RETRIEVAL_HISTORY: Spec = Spec {
    from: aliased!("retrieval_history"),
    ..spec(
        "retrieval_history",
        "t.session_id",
        Record::Uuid,
        &[
            Column::Text("query"),
            Column::Text("notice"),
            Column::Json("filters"),
        ],
    )
};

const RETRIEVAL_HISTORY_HITS: Spec = Spec {
    from: "retrieval_history_hits t JOIN retrieval_history h ON h.id = t.history_id",
    workspace: "h.workspace_id",
    project: "h.project_id",
    scope: "h.workspace_id = ?3 AND h.project_id = ?4",
    ..spec(
        "retrieval_history_hits",
        "h.session_id",
        Record::Uuid,
        &[Column::Json("explanation")],
    )
};

/// The row keeps `query_hash`, a digest of the original query, which does not
/// reveal it.
const QUERY_PAGE_SIGNALS: Spec = Spec {
    from: "query_page_signals t JOIN pages p ON p.id = t.page_id",
    key: Key::Columns(&["workspace_id", "project_id", "query_hash", "page_id"]),
    folded: true,
    ..spec(
        "query_page_signals",
        "p.path",
        Record::Text,
        &[Column::Text("query_text")],
    )
};

const AUDIT_LOG: Spec = Spec {
    from: aliased!("audit_log"),
    ..spec(
        "audit_log",
        "'#' || t.id",
        Record::Text,
        &[Column::Json("detail")],
    )
};

const PROFILE_CANDIDATES: Spec = Spec {
    from: aliased!("profile_candidates"),
    on_match: OnMatch::Delete,
    ..spec(
        "profile_candidates",
        "'#' || t.id",
        Record::Text,
        &[
            Column::Text("statement"),
            Column::Text("quote"),
            Column::Json("applies_to"),
        ],
    )
};

const AUTO_IMPROVE_RUNS: Spec = Spec {
    from: aliased!("auto_improve_runs"),
    ..spec(
        "auto_improve_runs",
        "t.id",
        Record::Uuid,
        &[
            Column::Text("summary"),
            Column::Json("warnings_json"),
            Column::Json("rejected_candidates_json"),
            Column::Json("config_json"),
        ],
    )
};

/// `body_sha256` follows the body, as the staging code computes it.
const AUTO_IMPROVE_PROPOSALS: Spec = Spec {
    from: aliased!("auto_improve_proposals"),
    sha: Some((0, "body_sha256")),
    ..spec(
        "auto_improve_proposals",
        "t.id",
        Record::Uuid,
        &[
            Column::Text("body_markdown"),
            Column::Text("title"),
            Column::Text("rationale"),
            Column::Json("evidence_json"),
            Column::Text("decision_reason"),
            Column::Json("patch_json"),
        ],
    )
};

const AUTO_IMPROVE_PROPOSAL_EVENTS: Spec = Spec {
    from: "auto_improve_proposal_events t JOIN auto_improve_proposals p ON p.id = t.proposal_id",
    workspace: "p.workspace_id",
    project: "p.project_id",
    scope: "p.workspace_id = ?3 AND p.project_id = ?4",
    ..spec(
        "auto_improve_proposal_events",
        "t.proposal_id",
        Record::Uuid,
        &[Column::Json("detail_json")],
    )
};

const AUTO_IMPROVE_REJECTIONS: Spec = Spec {
    from: aliased!("auto_improve_rejections"),
    ..spec(
        "auto_improve_rejections",
        "t.id",
        Record::Uuid,
        &[
            Column::Text("reason"),
            Column::Text("summary"),
            Column::Json("evidence_json"),
        ],
    )
};

const AUTO_IMPROVE_SCHEDULER_CLAIMS: Spec = Spec {
    from: aliased!("auto_improve_scheduler_claims"),
    ..spec(
        "auto_improve_scheduler_claims",
        "t.session_id",
        Record::Uuid,
        &[Column::Text("last_error")],
    )
};

const SESSION_CONSOLIDATION_JOBS: Spec = Spec {
    from: aliased!("session_consolidation_jobs"),
    key: Key::Columns(&["session_id", "generation"]),
    ..spec(
        "session_consolidation_jobs",
        "t.session_id",
        Record::Uuid,
        &[Column::Text("last_error")],
    )
};

const CONSOLIDATION_CHUNK_PROGRESS: Spec = Spec {
    from: aliased!("consolidation_chunk_progress"),
    ..spec(
        "consolidation_chunk_progress",
        "t.session_id",
        Record::Uuid,
        &[Column::Json("extraction_json")],
    )
};

/// No project: a scoped run's clause is always false here, and `?4` is named
/// only because every walk binds it.
const BOOTSTRAP_CHUNK_PROGRESS: Spec = Spec {
    from: aliased!("bootstrap_chunk_progress"),
    workspace: "NULL",
    project: "NULL",
    scope: "?3 IS NULL AND ?4 IS NULL",
    ..spec(
        "bootstrap_chunk_progress",
        "t.fingerprint",
        Record::Text,
        &[Column::Json("pages_json"), Column::Text("rationale")],
    )
};

const PAGE_FEEDBACK: Spec = Spec {
    from: "page_feedback t JOIN pages p ON p.id = t.page_id",
    ..spec(
        "page_feedback",
        "p.path",
        Record::Text,
        &[Column::Text("reason")],
    )
};

const PAGE_EMBED_FAILURES: Spec = Spec {
    from: "page_embed_failures t JOIN pages p ON p.id = t.page_id",
    workspace: "p.workspace_id",
    project: "p.project_id",
    scope: "p.workspace_id = ?3 AND p.project_id = ?4",
    ..spec(
        "page_embed_failures",
        "p.path",
        Record::Text,
        &[Column::Text("detail")],
    )
};

const PAGE_COLUMNS: &[Column] = &[
    Column::Text("title"),
    Column::Text("body"),
    Column::Json("frontmatter_json"),
];

const LIVE_PAGES: Spec = Spec {
    from: aliased!("pages"),
    filter: Some("t.is_latest = 1"),
    pages: true,
    ..spec("pages", "t.path", Record::Text, PAGE_COLUMNS)
};

/// The ledger-shaped live rows ride along so the content gate in Rust can
/// pick the real ledgers out of them; a prose page wearing the name stays a
/// live page.
const PAGE_HISTORY: Spec = Spec {
    from: aliased!("pages"),
    filter: Some(
        "(t.is_latest = 0 OR t.path = 'log.md' \
          OR t.path GLOB 'log-[0-9][0-9][0-9][0-9]-[0-9][0-9].md')",
    ),
    sha: Some((1, "body_sha256")),
    pages: true,
    ..spec("pages", "t.path", Record::Text, PAGE_COLUMNS)
};

const ENTITIES: Spec = Spec {
    from: aliased!("entities"),
    on_match: OnMatch::Delete,
    folded: true,
    ..spec("entities", "t.id", Record::Uuid, &[Column::Text("name")])
};

/// One batch of a walk.
#[derive(Debug, Clone, Copy)]
pub struct RedactBatch {
    /// The store to walk.
    pub table: RedactTable,
    /// One project, or every project when `None`.
    pub scope: Option<(WorkspaceId, ProjectId)>,
    /// Resume after this `rowid` (exclusive); `None` starts at the beginning.
    pub after: Option<i64>,
    /// Rows to read; at least one.
    pub limit: u32,
}

/// Where one redaction was found. Carries ids and a page path, never text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactHit {
    /// The store it was found in.
    pub table: RedactTable,
    /// Owning workspace (the recipient's, for a message); `None` for a row
    /// with no project.
    pub workspace_id: Option<WorkspaceId>,
    /// Owning project (the recipient's, for a message).
    pub project_id: Option<ProjectId>,
    /// Session, handoff, message, workstream, run or proposal id, page path,
    /// or row number. Never stored prose.
    pub record: String,
    /// The live version a caller must rewrite, for [`RedactTable::LivePages`].
    pub page_id: Option<PageId>,
    /// Rows at this location that matched.
    pub rows: u64,
    /// New redactions at this location.
    pub redactions: u64,
}

/// What one batch found and, unless it was a preview, rewrote.
#[derive(Debug, Clone, Default)]
pub struct RedactBatchOutcome {
    /// Rows read.
    pub rows_scanned: u64,
    /// Rows where the scrub adds at least one redaction (rewritten unless a
    /// preview or [`RedactTable::LivePages`]).
    pub rows_redacted: u64,
    /// Rows the scan matched that changed before the writer reached them, so
    /// the compare-and-set skipped them. Not in `rows_redacted`; the re-scan
    /// after the run finds them if they still match.
    pub rows_skipped: u64,
    /// New redactions by kind (`[REDACTED:<kind>]`).
    pub kinds: BTreeMap<String, u64>,
    /// Locations, one per distinct record in this batch.
    pub hits: Vec<RedactHit>,
    /// Pass as [`RedactBatch::after`] to continue; `None` when the walk is
    /// done.
    pub next_after: Option<i64>,
}

/// Count `[REDACTED:<kind>]` markers by kind.
fn markers(text: &str) -> BTreeMap<&str, u64> {
    const OPEN: &str = "[REDACTED:";
    let mut out = BTreeMap::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        match after.find(']') {
            Some(end) if end > 0 && !after[..end].contains(['[', '\n']) => {
                *out.entry(&after[..end]).or_insert(0) += 1;
                rest = &after[end + 1..];
            }
            _ => rest = after,
        }
    }
    out
}

/// The scrubbed form of one stored value, or `None` when it is unchanged.
#[cfg(test)]
fn scrub_column(sanitizer: &Sanitizer, column: Column, old: &str) -> Option<String> {
    scrub_column_checked(sanitizer, column, old).map(|(new, _)| new)
}

/// [`scrub_column`], and whether a rule (or the run's value) changed the
/// text, as opposed to only stripping control characters. Decided by
/// comparing against the control-stripped original, not by counting
/// markers: a rule that swallows an old marker together with a new match
/// removes a credential while the marker count stays level or drops.
fn scrub_column_checked(
    sanitizer: &Sanitizer,
    column: Column,
    old: &str,
) -> Option<(String, bool)> {
    if let Column::Json(_) = column
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(old)
    {
        let scrubbed = settle(value.clone(), |v| sanitizer.scrub_json(v.clone()));
        if scrubbed == value {
            return None;
        }
        let redacted = scrubbed != sanitizer.strip_controls_json(value);
        return Some((serde_json::to_string(&scrubbed).ok()?, redacted));
    }
    let new = settle(old.to_string(), |text| sanitizer.scrub(text));
    if new == old {
        return None;
    }
    let redacted = new != sanitizer.strip_controls(old);
    Some((new, redacted))
}

/// Scrub until the output stops changing (at most a few passes). A rule
/// can match text an earlier pass produced (`token=` followed by a marker
/// and more text), so one pass is not always a fixed point; writing the
/// fixed point is what lets the re-scan after an apply find nothing.
fn settle<T: PartialEq>(first: T, scrub: impl Fn(&T) -> T) -> T {
    let mut current = scrub(&first);
    for _ in 0..4 {
        let next = scrub(&current);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

/// The kinds a redaction adds, for the report. When the new text adds no
/// marker (a rule merged an old one into a new match), each kind whose
/// count moved is reported once, or `other` when none did.
fn redaction_kinds(old: &str, new: &str) -> BTreeMap<String, u64> {
    let added = added_markers(old, new);
    if !added.is_empty() {
        return added;
    }
    let before = markers(old);
    let after = markers(new);
    let mut moved: BTreeMap<String, u64> = before
        .keys()
        .chain(after.keys())
        .filter(|kind| before.get(*kind) != after.get(*kind))
        .map(|kind| ((*kind).to_string(), 1))
        .collect();
    if moved.is_empty() {
        moved.insert("other".to_string(), 1);
    }
    moved
}

/// New redactions `new` carries over `old`, by kind.
fn added_markers(old: &str, new: &str) -> BTreeMap<String, u64> {
    let before = markers(old);
    markers(new)
        .into_iter()
        .filter_map(|(kind, count)| {
            let added = count.saturating_sub(before.get(kind).copied().unwrap_or(0));
            (added > 0).then(|| (kind.to_string(), added))
        })
        .collect()
}

/// Scrub one stored text (a wiki file line, a sidecar) the way a walk scrubs
/// a column: the new text and the redactions it adds, or `None` when the
/// sanitizer adds none.
#[must_use]
pub fn rescrub_text(sanitizer: &Sanitizer, old: &str) -> Option<(String, BTreeMap<String, u64>)> {
    let (new, redacted) = scrub_column_checked(sanitizer, Column::Text(""), old)?;
    redacted.then(|| {
        let kinds = redaction_kinds(old, &new);
        (new, kinds)
    })
}

fn uuid_text(bytes: &[u8]) -> String {
    uuid::Uuid::from_slice(bytes).map_or_else(|_| "?".to_string(), |id| id.to_string())
}

/// Text a batch may load at once, summed over its columns. A superseded
/// pre-2.1.1 hook ledger version can hold hundreds of megabytes, so a row
/// count alone does not bound a batch's memory. A batch always takes at least
/// one row, whatever its size.
const BATCH_TEXT_BUDGET: i64 = 32 * 1024 * 1024;

fn key_columns(spec: &Spec) -> Vec<String> {
    match spec.key {
        Key::Rowid => vec!["t.rowid".to_string()],
        Key::Columns(cols) => cols.iter().map(|c| format!("t.{c}")).collect(),
    }
}

/// The batch query, or with `sizes` its cheap twin that returns each row's
/// total text length so the batch can be cut to the budget first.
fn select_sql(spec: &Spec, sizes: bool) -> String {
    let mut sql = if sizes {
        let lengths: Vec<String> = spec
            .columns
            .iter()
            .map(|c| format!("coalesce(length(t.{}), 0)", c.name()))
            .collect();
        format!("SELECT {}", lengths.join(" + "))
    } else {
        let columns: Vec<String> = spec
            .columns
            .iter()
            .map(|c| format!("t.{}", c.name()))
            .collect();
        let mut sql = format!(
            "SELECT {}, {}, {}, {}, {}",
            key_columns(spec).join(", "),
            spec.workspace,
            spec.project,
            spec.record,
            columns.join(", ")
        );
        if spec.pages {
            sql.push_str(", t.is_latest, t.id, t.path_search");
        }
        sql
    };
    let resume = match spec.key {
        Key::Rowid => "(?1 IS NULL OR t.rowid > ?1)",
        Key::Columns(_) => "1",
    };
    sql.push_str(&format!(
        " FROM {} WHERE {resume} AND (?3 IS NULL OR ({}))",
        spec.from, spec.scope
    ));
    if let Some(filter) = spec.filter {
        sql.push_str(" AND ");
        sql.push_str(filter);
    }
    sql.push_str(&format!(" ORDER BY {}", key_columns(spec).join(", ")));
    sql.push_str(match spec.key {
        Key::Rowid => " LIMIT ?2",
        Key::Columns(_) => " LIMIT ?2 OFFSET coalesce(?1, 0)",
    });
    sql
}

/// A row read for the walk.
struct Row {
    /// Primary key values, in [`key_columns`] order.
    key: Vec<rusqlite::types::Value>,
    workspace: Option<Vec<u8>>,
    project: Option<Vec<u8>>,
    record: String,
    values: Vec<Option<String>>,
    page: Option<PageRow>,
}

impl Row {
    fn rowid(&self) -> Option<i64> {
        match self.key.first() {
            Some(rusqlite::types::Value::Integer(id)) if self.key.len() == 1 => Some(*id),
            _ => None,
        }
    }
}

struct PageRow {
    is_latest: bool,
    id: Vec<u8>,
    path_search: String,
}

/// One row a scan matched: the values it read and its scrubbed columns.
struct Rewrite {
    row: Row,
    changed: Vec<(usize, String)>,
}

/// The rewrites one scanned batch needs, for [`redact_stored_apply`]. The
/// scrub (the expensive part) runs on a reader; the writer only applies
/// these, each conditional on the row still holding what was scanned.
pub struct RedactPlan {
    table: RedactTable,
    rewrites: Vec<Rewrite>,
}

impl RedactPlan {
    /// Rows the plan would rewrite.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rewrites.len()
    }

    /// Whether there is nothing to rewrite.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rewrites.is_empty()
    }
}

/// Read the next batch, cut to [`BATCH_TEXT_BUDGET`]. The cursor is where
/// the next batch starts, or `None` at the end.
fn read_rows(
    conn: &Connection,
    spec: &Spec,
    batch: &RedactBatch,
) -> StoreResult<(Vec<Row>, Option<i64>)> {
    let (ws, proj) = match batch.scope {
        Some((ws, proj)) => (Some(ws.as_bytes().to_vec()), Some(proj.as_bytes().to_vec())),
        None => (None, None),
    };
    let requested = i64::from(batch.limit.max(1));
    let sizes: Vec<i64> = {
        let mut stmt = conn.prepare_cached(&select_sql(spec, true))?;
        let args: [&dyn ToSql; 4] = [&batch.after, &requested, &ws, &proj];
        stmt.query_map(&args[..], |row| row.get::<_, i64>(0))?
            .collect::<Result<_, _>>()?
    };
    let mut take: i64 = 0;
    let mut loaded: i64 = 0;
    for size in &sizes {
        if take > 0 && loaded.saturating_add(*size) > BATCH_TEXT_BUDGET {
            break;
        }
        loaded = loaded.saturating_add(*size);
        take += 1;
    }
    let more = sizes.len() as i64 == requested || take < sizes.len() as i64;
    if take == 0 {
        return Ok((Vec::new(), None));
    }
    let mut stmt = conn.prepare_cached(&select_sql(spec, false))?;
    let args: [&dyn ToSql; 4] = [&batch.after, &take, &ws, &proj];
    let width = spec.columns.len();
    let keys = key_columns(spec).len();
    let rows = stmt.query_map(&args[..], |row| {
        let mut key = Vec::with_capacity(keys);
        for i in 0..keys {
            key.push(row.get::<_, rusqlite::types::Value>(i)?);
        }
        let record = match spec.record_kind {
            Record::Uuid => row
                .get::<_, Option<Vec<u8>>>(keys + 2)?
                .map_or_else(|| "-".to_string(), |b| uuid_text(&b)),
            Record::Text => row.get::<_, Option<String>>(keys + 2)?.unwrap_or_default(),
        };
        let first = keys + 3;
        let mut values = Vec::with_capacity(width);
        for i in 0..width {
            values.push(row.get::<_, Option<String>>(first + i)?);
        }
        let page = if spec.pages {
            Some(PageRow {
                is_latest: row.get::<_, i64>(first + width)? != 0,
                id: row.get(first + width + 1)?,
                path_search: row
                    .get::<_, Option<String>>(first + width + 2)?
                    .unwrap_or_default(),
            })
        } else {
            None
        };
        Ok(Row {
            key,
            workspace: row.get(keys)?,
            project: row.get(keys + 1)?,
            record,
            values,
            page,
        })
    })?;
    let rows: Vec<Row> = rows.collect::<Result<_, _>>()?;
    let next = if more {
        match spec.key {
            Key::Rowid => rows.last().and_then(Row::rowid),
            Key::Columns(_) => Some(batch.after.unwrap_or(0) + rows.len() as i64),
        }
    } else {
        None
    };
    Ok((rows, next))
}

/// Whether a live page row is a hook event ledger: the filename shape *and*
/// the shared content gate, so a prose page named `log-2026-09.md` is not.
fn is_detached_ledger(path: &str, body: Option<&str>) -> bool {
    ai_memory_core::log_ledger::is_log_ledger_path(path)
        && body.is_some_and(|body| {
            let prefix = ai_memory_core::truncate_utf8_bytes(
                body,
                ai_memory_core::log_ledger::GATE_PREFIX_BYTES,
            );
            ai_memory_core::log_ledger::body_opens_with_log_ledger(&prefix)
        })
}

/// Scan one batch and, when `apply`, rewrite the rows that gain a redaction
/// on the same connection: [`redact_stored_scan`] then
/// [`redact_stored_apply`]. A preview (`apply: false`) never writes. The
/// server runs the two halves on a reader and the writer instead (see
/// [`crate::ReaderPool::redact_stored_scan`]); this form serves previews and
/// tests.
///
/// # Errors
/// Propagates SQL errors.
pub fn redact_stored_batch(
    conn: &Connection,
    batch: &RedactBatch,
    sanitizer: &Sanitizer,
    apply: bool,
) -> StoreResult<RedactBatchOutcome> {
    let (mut outcome, plan) = redact_stored_scan(conn, batch, sanitizer)?;
    if apply {
        let skipped = redact_stored_apply(conn, &plan)?;
        outcome.rows_redacted -= skipped;
        outcome.rows_skipped += skipped;
    }
    Ok(outcome)
}

/// Scan one batch: what the sanitizer would redact, and the plan that
/// rewrites it. Read-only. [`RedactTable::LivePages`] plans nothing: live
/// pages are rewritten through the wiki.
///
/// # Errors
/// Propagates SQL errors.
pub fn redact_stored_scan(
    conn: &Connection,
    batch: &RedactBatch,
    sanitizer: &Sanitizer,
) -> StoreResult<(RedactBatchOutcome, RedactPlan)> {
    let spec = batch.table.spec();
    let folded;
    let sanitizer = if spec.folded {
        folded = sanitizer.with_folded_literals();
        &folded
    } else {
        sanitizer
    };
    let (rows, next_after) = read_rows(conn, spec, batch)?;
    let mut outcome = RedactBatchOutcome {
        rows_scanned: rows.len() as u64,
        next_after,
        ..RedactBatchOutcome::default()
    };
    let mut plan = RedactPlan {
        table: batch.table,
        rewrites: Vec::new(),
    };

    type HitKey = (Option<Vec<u8>>, Option<Vec<u8>>, String);
    let mut hits: BTreeMap<HitKey, RedactHit> = BTreeMap::new();
    for row in rows {
        if let Some(page) = &row.page {
            let detached =
                page.is_latest && is_detached_ledger(&row.record, row.values[1].as_deref());
            let wanted = match batch.table {
                RedactTable::LivePages => page.is_latest && !detached,
                _ => !page.is_latest || detached,
            };
            if !wanted {
                continue;
            }
        }

        let mut changed: Vec<(usize, String)> = Vec::new();
        let mut added: BTreeMap<String, u64> = BTreeMap::new();
        for (i, column) in spec.columns.iter().enumerate() {
            let Some(old) = row.values[i].as_deref() else {
                continue;
            };
            if let Some((new, redacted)) = scrub_column_checked(sanitizer, *column, old) {
                if !redacted {
                    // Only control characters went: not a redaction, and
                    // rewriting for it would make every run report noise.
                    continue;
                }
                for (kind, n) in redaction_kinds(old, &new) {
                    *added.entry(kind).or_insert(0) += n;
                }
                changed.push((i, new));
            }
        }
        if changed.is_empty() {
            continue;
        }

        let redactions: u64 = added.values().sum();
        outcome.rows_redacted += 1;
        for (kind, n) in &added {
            *outcome.kinds.entry(kind.clone()).or_insert(0) += n;
        }
        let page_id = match (&row.page, batch.table) {
            (Some(page), RedactTable::LivePages) => Some(PageId::from_slice(&page.id)?),
            _ => None,
        };
        let hit = hits
            .entry((
                row.workspace.clone(),
                row.project.clone(),
                row.record.clone(),
            ))
            .or_insert(RedactHit {
                table: batch.table,
                workspace_id: row
                    .workspace
                    .as_deref()
                    .map(WorkspaceId::from_slice)
                    .transpose()?,
                project_id: row
                    .project
                    .as_deref()
                    .map(ProjectId::from_slice)
                    .transpose()?,
                record: row.record.clone(),
                page_id,
                rows: 0,
                redactions: 0,
            });
        hit.rows += 1;
        hit.redactions += redactions;

        if batch.table != RedactTable::LivePages {
            plan.rewrites.push(Rewrite { row, changed });
        }
    }
    outcome.hits = hits.into_values().collect();
    Ok((outcome, plan))
}

/// Redact one batch the way the server does: scanned and scrubbed on a
/// reader, then applied by the writer in one short transaction with
/// compare-and-set. Rows that changed in between are counted in
/// `rows_skipped`, not `rows_redacted`.
///
/// # Errors
/// Propagates SQL, pool or writer errors.
pub async fn redact_stored_apply_batch(
    reader: &crate::ReaderPool,
    writer: &crate::WriterHandle,
    batch: RedactBatch,
    sanitizer: Sanitizer,
) -> StoreResult<RedactBatchOutcome> {
    let (mut outcome, plan) = reader.redact_stored_scan(batch, sanitizer).await?;
    if !plan.is_empty() {
        let skipped = writer.redact_stored_apply(plan).await?;
        outcome.rows_redacted -= skipped;
        outcome.rows_skipped += skipped;
    }
    Ok(outcome)
}

/// Record one applied redaction run in `audit_log` (op `redact_rescrub`).
/// `detail` is the caller's summary (actor, scope, counts, whether a value
/// was searched for); it must never carry the value or `allow_text`.
///
/// `names_match` says the run left a name that holds a credential. Renaming or
/// deleting what it names frees those bytes outside any redaction, so the
/// reclaim is owed from here.
///
/// # Errors
/// Propagates SQL errors.
pub fn record_redact_run(
    conn: &Connection,
    scope: Option<(WorkspaceId, ProjectId)>,
    detail: &str,
    names_match: bool,
) -> StoreResult<()> {
    if names_match {
        crate::maintenance::owe_redact_reclaim(conn)?;
    }
    let at = jiff::Timestamp::now().as_microsecond();
    conn.execute(
        "INSERT INTO audit_log (at, op, workspace_id, project_id, detail) \
         VALUES (?1, 'redact_rescrub', ?2, ?3, ?4)",
        params![
            at,
            scope.map(|(ws, _)| ws.as_bytes().to_vec()),
            scope.map(|(_, proj)| proj.as_bytes().to_vec()),
            detail,
        ],
    )?;
    Ok(())
}

/// Apply a scanned plan and return how many rows it skipped. `conn` must be
/// a transaction (the writer opens one per batch), so the rows, the FTS
/// triggers and the CJK re-index commit together.
///
/// Each row is rewritten only if every walked column still holds what the
/// scan read (and a page version is still as latest as it was): a row that
/// changed in between is skipped and counted, never overwritten with a
/// scrub of stale text.
///
/// # Errors
/// Propagates SQL errors; the caller's transaction rolls the batch back.
pub fn redact_stored_apply(conn: &Connection, plan: &RedactPlan) -> StoreResult<u64> {
    let spec = plan.table.spec();
    if plan.table == RedactTable::LivePages || plan.rewrites.is_empty() {
        return Ok(0);
    }
    let cjk_watermark = match plan.table {
        RedactTable::Observations => Some((
            "cjk_observations",
            crate::ops::load_backfill_watermark(conn, "cjk_observations")?,
        )),
        RedactTable::PageHistory => Some((
            "cjk_pages",
            crate::ops::load_backfill_watermark(conn, "cjk_pages")?,
        )),
        _ => None,
    };
    let mut skipped = 0;
    for rewrite in &plan.rewrites {
        if !rewrite_row(conn, spec, &rewrite.row, &rewrite.changed)? {
            skipped += 1;
        }
    }
    if skipped < plan.rewrites.len() as u64 {
        crate::maintenance::owe_redact_reclaim(conn)?;
    }
    if let Some((name, Some(watermark))) = cjk_watermark {
        // The CJK update triggers lowered the watermark to make the backfill
        // revisit these rows; `rewrite_row` already re-indexed them in this
        // transaction, so the backfill has nothing to revisit.
        conn.execute(
            "UPDATE backfill_watermarks SET max_rowid = ?2 WHERE name = ?1",
            params![name, watermark],
        )?;
    }
    Ok(skipped)
}

/// `WHERE` clause addressing one row by its key, with parameters from `?1`.
fn key_clause(spec: &Spec) -> String {
    match spec.key {
        Key::Rowid => "rowid = ?1".to_string(),
        Key::Columns(cols) => cols
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{c} = ?{}", i + 1))
            .collect::<Vec<_>>()
            .join(" AND "),
    }
}

/// The compare-and-set half of a rewrite's `WHERE`: every walked column
/// `IS` the value the scan read, and for a page version its `is_latest`,
/// numbered from `?{first}`. Returns the clause and its values.
fn unchanged_clause(spec: &Spec, row: &Row, first: usize) -> (String, Vec<rusqlite::types::Value>) {
    use rusqlite::types::Value;
    let mut parts = Vec::new();
    let mut values = Vec::new();
    for (i, column) in spec.columns.iter().enumerate() {
        parts.push(format!("{} IS ?{}", column.name(), first + i));
        values.push(row.values[i].clone().map_or(Value::Null, Value::Text));
    }
    if let Some(page) = &row.page {
        parts.push(format!("is_latest = ?{}", first + values.len()));
        values.push(Value::Integer(i64::from(page.is_latest)));
    }
    (parts.join(" AND "), values)
}

/// The topic key of a profile candidate about to be deleted: the words of
/// its statement, credential included. `None` when it has none.
fn profile_topic(conn: &Connection, spec: &Spec, row: &Row) -> StoreResult<Option<String>> {
    let sql = format!(
        "SELECT topic_key FROM profile_candidates WHERE {} AND topic_key <> ''",
        key_clause(spec)
    );
    Ok(conn
        .query_row(&sql, rusqlite::params_from_iter(&row.key), |row| row.get(0))
        .optional()?)
}

/// Rewrite (or delete) one scanned row; `false` when it changed since the
/// scan and was left alone.
fn rewrite_row(
    conn: &Connection,
    spec: &Spec,
    row: &Row,
    changed: &[(usize, String)],
) -> StoreResult<bool> {
    let keys = row.key.len();
    if spec.on_match == OnMatch::Delete {
        let (unchanged, old) = unchanged_clause(spec, row, keys + 1);
        let sql = format!(
            "DELETE FROM {} WHERE {} AND {unchanged}",
            spec.table,
            key_clause(spec)
        );
        let mut args: Vec<&dyn ToSql> = row.key.iter().map(|v| v as &dyn ToSql).collect();
        args.extend(old.iter().map(|v| v as &dyn ToSql));
        let topic = if spec.table == "profile_candidates" && changed.iter().any(|(i, _)| *i == 0) {
            profile_topic(conn, spec, row)?
        } else {
            None
        };
        let deleted = conn.execute(&sql, &args[..])? > 0;
        if deleted && let Some(topic) = topic {
            // The profile entry written from this statement copied its topic
            // key. That row sits in the profile's own project, so it is found
            // by the key, not by the run's scope. It stays while another
            // project's candidate has the same topic: it may be the record
            // that a user removed the entry, and without it the next harvest
            // would write that statement into a page again.
            conn.execute(
                "DELETE FROM profile_entry_ledger WHERE topic_key = ?1 \
                   AND NOT EXISTS (SELECT 1 FROM profile_candidates WHERE topic_key = ?1)",
                params![topic],
            )?;
        }
        return Ok(deleted);
    }
    let mut sets: Vec<String> = changed
        .iter()
        .enumerate()
        .map(|(n, (i, _))| format!("{} = ?{}", spec.columns[*i].name(), keys + n + 1))
        .collect();
    let final_value = |i: usize| -> Option<&str> {
        changed
            .iter()
            .find(|(c, _)| *c == i)
            .map(|(_, v)| v.as_str())
            .or(row.values[i].as_deref())
    };
    let sha = match spec.sha {
        Some((index, column)) if changed.iter().any(|(c, _)| *c == index) => {
            let digest: [u8; 32] =
                Sha256::digest(final_value(index).unwrap_or_default().as_bytes()).into();
            sets.push(format!("{column} = ?{}", keys + changed.len() + 1));
            Some(digest)
        }
        _ => None,
    };
    let (unchanged, old) = unchanged_clause(
        spec,
        row,
        keys + changed.len() + usize::from(sha.is_some()) + 1,
    );
    let sql = format!(
        "UPDATE {} SET {} WHERE {} AND {unchanged}",
        spec.table,
        sets.join(", "),
        key_clause(spec)
    );
    let mut args: Vec<&dyn ToSql> = row.key.iter().map(|v| v as &dyn ToSql).collect();
    for (_, value) in changed {
        args.push(value);
    }
    if let Some(sha) = &sha {
        args.push(sha);
    }
    args.extend(old.iter().map(|v| v as &dyn ToSql));
    if conn.execute(&sql, &args[..])? == 0 {
        return Ok(false);
    }

    // Both CJK-indexed tables put `title` and `body` first. Their update
    // triggers drop the derived row only when one of those changed, so only
    // then is there a row to put back; the explicit delete keeps the insert
    // safe whichever way a trigger is written.
    let text_changed = changed.iter().any(|(i, _)| *i < 2);
    let Some(rowid) = row.rowid() else {
        return Ok(true);
    };
    match spec.table {
        "observations" if text_changed => {
            conn.execute(
                "DELETE FROM observations_cjk_fts WHERE rowid = ?1",
                params![rowid],
            )?;
            crate::ops::index_observation_cjk(
                conn,
                rowid,
                final_value(0).unwrap_or_default(),
                final_value(1).unwrap_or_default(),
            )?;
        }
        "pages" => {
            if text_changed {
                let path_search = row.page.as_ref().map_or("", |p| p.path_search.as_str());
                conn.execute("DELETE FROM pages_cjk_fts WHERE rowid = ?1", params![rowid])?;
                crate::ops::index_page_cjk(
                    conn,
                    rowid,
                    final_value(0).unwrap_or_default(),
                    final_value(1).unwrap_or_default(),
                    path_search,
                )?;
            }
            // The vectors were computed from the unredacted text.
            if let Some(page) = &row.page {
                conn.execute(
                    "DELETE FROM page_embeddings WHERE page_id = ?1",
                    params![page.id],
                )?;
                conn.execute(
                    "DELETE FROM page_abstract_embeddings WHERE page_id = ?1",
                    params![page.id],
                )?;
            }
        }
        _ => {}
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_count_each_kind_and_ignore_unclosed_brackets() {
        let m =
            markers("a [REDACTED:custom] b [REDACTED:custom] [REDACTED:github_token] [REDACTED:");
        assert_eq!(m.get("custom"), Some(&2));
        assert_eq!(m.get("github_token"), Some(&1));
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn added_markers_reports_only_new_redactions() {
        let old = "kept [REDACTED:custom] and CANARY";
        let new = "kept [REDACTED:custom] and [REDACTED:custom]";
        assert_eq!(
            added_markers(old, new),
            BTreeMap::from([("custom".to_string(), 1)])
        );
        assert!(added_markers(new, new).is_empty());
    }

    fn canary_sanitizer() -> Sanitizer {
        Sanitizer::new(&ai_memory_core::SanitizeConfig {
            extra_patterns: vec!["CANARY-[a-z]+-[0-9]+".into()],
            allowlist: Vec::new(),
        })
        .unwrap()
    }

    #[test]
    fn json_columns_are_scrubbed_by_value_and_left_alone_when_clean() {
        let s = canary_sanitizer();
        let col = Column::Json("x");
        assert_eq!(scrub_column(&s, col, r#"["clean", "also clean"]"#), None);
        // Formatting differences alone never count as a change.
        assert_eq!(scrub_column(&s, col, "[ \"clean\" ]"), None);
        let new = scrub_column(&s, col, r#"["see CANARY-old-1234"]"#).unwrap();
        assert_eq!(new, r#"["see [REDACTED:custom]"]"#);
        // Not JSON: scrubbed as text.
        assert_eq!(
            scrub_column(&s, col, "not json CANARY-old-1234").as_deref(),
            Some("not json [REDACTED:custom]")
        );
    }

    #[test]
    fn the_sanitizers_own_output_is_a_fixed_point() {
        let s = canary_sanitizer();
        let once = s.scrub("token CANARY-old-1234 and ghp_FAKE0123456789ABCDEFGHIJ0123456789AB");
        assert!(once.contains("[REDACTED:"), "{once}");
        assert_eq!(scrub_column(&s, Column::Text("x"), &once), None);
    }

    /// Text around old markers, new matches and credential prefixes, mixed
    /// at random (a fixed seed, so a failure reproduces): every change a
    /// rule makes is reported, a control-only change never is, and a second
    /// pass over the result finds nothing, so a run converges.
    #[test]
    fn every_rule_change_is_reported_and_a_second_pass_finds_nothing() {
        let s = canary_sanitizer();
        let pieces = [
            "[REDACTED:custom]",
            "[REDACTED:api_key]",
            "[REDACTED:literal]",
            "CANARY-a-1",
            "password=",
            "password: ",
            " ",
            "Bearer ",
            "x",
            "[",
            "]",
            ":",
            "sk-",
            "token=",
            "\"",
            "AKIA",
            "ghp_",
            "abcdefghijklmnopqrstuvwxyz0123456789ABCD",
            "=",
            "/",
            "@",
            "https://u:",
            "\u{200b}",
            "\u{1b}[31m",
        ];
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..10_000 {
            let n = 2 + (next() % 7) as usize;
            let text: String = (0..n)
                .map(|_| pieces[(next() % pieces.len() as u64) as usize])
                .collect();
            let scrubbed = settle(text.clone(), |t| s.scrub(t));
            let rule_changed = scrubbed != s.strip_controls(&text);
            let reported = rescrub_text(&s, &text);
            assert_eq!(reported.is_some(), rule_changed, "{text:?} -> {scrubbed:?}");
            if let Some((new, kinds)) = reported {
                assert_eq!(new, scrubbed);
                assert!(!kinds.is_empty(), "{text:?}");
                assert!(
                    rescrub_text(&s, &new).is_none(),
                    "a second pass changed {new:?}"
                );
            }
        }
        // The case marker counting missed: a URL-credential rule swallows an
        // old marker with two new matches, so the count of markers drops.
        let text = "https://u:=CANARY-a-1@[REDACTED:api_key]sk-CANARY-a-1CANARY-a-1";
        let (new, kinds) = rescrub_text(&s, text).expect("reported");
        assert!(!new.contains("CANARY"), "{new}");
        assert!(
            added_markers(text, &new).is_empty(),
            "still the case it was"
        );
        assert!(!kinds.is_empty());
    }
}
