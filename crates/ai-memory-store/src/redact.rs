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
use rusqlite::{Connection, ToSql, params};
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
    /// `observations.title` and `body`.
    Observations,
    /// `handoffs.summary` and its three JSON list columns.
    Handoffs,
    /// `agent_messages.subject`, `body` and `evidence`.
    AgentMessages,
    /// `workstream_events.content` and `metadata_json`.
    WorkstreamEvents,
    /// `retrieval_history.query`, `notice` and `filters`.
    RetrievalHistory,
    /// Live, non-ledger page rows. Scan only: the caller rewrites these
    /// through the wiki, because the file on disk is their source of truth.
    LivePages,
    /// Superseded page versions plus the detached live rows of hook event
    /// ledgers. Rewritten in place.
    PageHistory,
}

impl RedactTable {
    /// Raw history, in the order an apply run rewrites it: before any page,
    /// so a consolidation running meanwhile cannot rebuild a page from text
    /// that still holds the value.
    pub const RAW_HISTORY: [Self; 5] = [
        Self::Observations,
        Self::Handoffs,
        Self::AgentMessages,
        Self::WorkstreamEvents,
        Self::RetrievalHistory,
    ];

    /// Stable wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observations => "observations",
            Self::Handoffs => "handoffs",
            Self::AgentMessages => "agent_messages",
            Self::WorkstreamEvents => "workstream_events",
            Self::RetrievalHistory => "retrieval_history",
            Self::LivePages => "live_pages",
            Self::PageHistory => "page_history",
        }
    }

    fn spec(self) -> &'static Spec {
        match self {
            Self::Observations => &OBSERVATIONS,
            Self::Handoffs => &HANDOFFS,
            Self::AgentMessages => &AGENT_MESSAGES,
            Self::WorkstreamEvents => &WORKSTREAM_EVENTS,
            Self::RetrievalHistory => &RETRIEVAL_HISTORY,
            Self::LivePages => &LIVE_PAGES,
            Self::PageHistory => &PAGE_HISTORY,
        }
    }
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
    /// Plain text (a page path).
    Text,
}

/// One table's walk. Every SQL fragment is a constant: nothing here is built
/// from caller input.
struct Spec {
    table: &'static str,
    from: &'static str,
    workspace: &'static str,
    project: &'static str,
    record: &'static str,
    record_kind: Record,
    /// Must reference `?3` (workspace) and `?4` (project).
    scope: &'static str,
    /// Extra row filter, always applied.
    filter: Option<&'static str>,
    columns: &'static [Column],
    pages: bool,
}

const OBSERVATIONS: Spec = Spec {
    table: "observations",
    from: "observations t",
    workspace: "t.workspace_id",
    project: "t.project_id",
    record: "t.session_id",
    record_kind: Record::Uuid,
    scope: "t.workspace_id = ?3 AND t.project_id = ?4",
    filter: None,
    columns: &[Column::Text("title"), Column::Text("body")],
    pages: false,
};

const HANDOFFS: Spec = Spec {
    table: "handoffs",
    from: "handoffs t",
    workspace: "t.workspace_id",
    project: "t.project_id",
    record: "t.id",
    record_kind: Record::Uuid,
    scope: "t.workspace_id = ?3 AND t.project_id = ?4",
    filter: None,
    columns: &[
        Column::Text("summary"),
        Column::Json("open_questions"),
        Column::Json("next_steps"),
        Column::Json("files_touched"),
    ],
    pages: false,
};

/// A message belongs to both ends: a project's scope covers its inbox and
/// its outbox, the same two views `memory_message_list` gives it.
const AGENT_MESSAGES: Spec = Spec {
    table: "agent_messages",
    from: "agent_messages t",
    workspace: "t.to_workspace_id",
    project: "t.to_project_id",
    record: "t.id",
    record_kind: Record::Uuid,
    scope: "((t.to_workspace_id = ?3 AND t.to_project_id = ?4) \
             OR (t.from_workspace_id = ?3 AND t.from_project_id = ?4))",
    filter: None,
    columns: &[
        Column::Text("subject"),
        Column::Text("body"),
        Column::Text("evidence"),
    ],
    pages: false,
};

const WORKSTREAM_EVENTS: Spec = Spec {
    table: "workstream_events",
    from: "workstream_events t JOIN workstreams w ON w.id = t.workstream_id",
    workspace: "w.workspace_id",
    project: "w.project_id",
    record: "t.workstream_id",
    record_kind: Record::Uuid,
    scope: "w.workspace_id = ?3 AND w.project_id = ?4",
    filter: None,
    columns: &[Column::Text("content"), Column::Json("metadata_json")],
    pages: false,
};

const RETRIEVAL_HISTORY: Spec = Spec {
    table: "retrieval_history",
    from: "retrieval_history t",
    workspace: "t.workspace_id",
    project: "t.project_id",
    record: "t.session_id",
    record_kind: Record::Uuid,
    scope: "t.workspace_id = ?3 AND t.project_id = ?4",
    filter: None,
    columns: &[
        Column::Text("query"),
        Column::Text("notice"),
        Column::Json("filters"),
    ],
    pages: false,
};

const PAGE_COLUMNS: &[Column] = &[
    Column::Text("title"),
    Column::Text("body"),
    Column::Json("frontmatter_json"),
];

const LIVE_PAGES: Spec = Spec {
    table: "pages",
    from: "pages t",
    workspace: "t.workspace_id",
    project: "t.project_id",
    record: "t.path",
    record_kind: Record::Text,
    scope: "t.workspace_id = ?3 AND t.project_id = ?4",
    filter: Some("t.is_latest = 1"),
    columns: PAGE_COLUMNS,
    pages: true,
};

/// The ledger-shaped live rows ride along so the content gate in Rust can
/// pick the real ledgers out of them; a prose page wearing the name stays a
/// live page.
const PAGE_HISTORY: Spec = Spec {
    table: "pages",
    from: "pages t",
    workspace: "t.workspace_id",
    project: "t.project_id",
    record: "t.path",
    record_kind: Record::Text,
    scope: "t.workspace_id = ?3 AND t.project_id = ?4",
    filter: Some(
        "(t.is_latest = 0 OR t.path = 'log.md' \
          OR t.path GLOB 'log-[0-9][0-9][0-9][0-9]-[0-9][0-9].md')",
    ),
    columns: PAGE_COLUMNS,
    pages: true,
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
    /// Owning workspace (the recipient's, for a message).
    pub workspace_id: WorkspaceId,
    /// Owning project (the recipient's, for a message).
    pub project_id: ProjectId,
    /// Session id (observations, retrieval history), handoff, message or
    /// workstream id, or page path.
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
fn scrub_column(sanitizer: &Sanitizer, column: Column, old: &str) -> Option<String> {
    let new = match column {
        Column::Text(_) => sanitizer.scrub(old),
        Column::Json(_) => match serde_json::from_str::<serde_json::Value>(old) {
            Ok(value) => {
                let scrubbed = sanitizer.scrub_json(value.clone());
                if scrubbed == value {
                    return None;
                }
                serde_json::to_string(&scrubbed).ok()?
            }
            Err(_) => sanitizer.scrub(old),
        },
    };
    (new != old).then_some(new)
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

fn uuid_text(bytes: &[u8]) -> String {
    uuid::Uuid::from_slice(bytes).map_or_else(|_| "?".to_string(), |id| id.to_string())
}

/// Text a batch may load at once, summed over its columns. A superseded
/// pre-2.1.1 hook ledger version can hold hundreds of megabytes, so a row
/// count alone does not bound a batch's memory. A batch always takes at least
/// one row, whatever its size.
const BATCH_TEXT_BUDGET: i64 = 32 * 1024 * 1024;

/// The batch query, or with `sizes` its cheap twin that returns each row's
/// `rowid` and total text length so the batch can be cut to the budget first.
fn select_sql(spec: &Spec, sizes: bool) -> String {
    let mut sql = if sizes {
        let lengths: Vec<String> = spec
            .columns
            .iter()
            .map(|c| format!("coalesce(length(t.{}), 0)", c.name()))
            .collect();
        format!("SELECT t.rowid, {}", lengths.join(" + "))
    } else {
        let columns: Vec<String> = spec
            .columns
            .iter()
            .map(|c| format!("t.{}", c.name()))
            .collect();
        let mut sql = format!(
            "SELECT t.rowid, {}, {}, {}, {}",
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
    sql.push_str(&format!(
        " FROM {} WHERE (?1 IS NULL OR t.rowid > ?1) AND (?3 IS NULL OR ({}))",
        spec.from, spec.scope
    ));
    if let Some(filter) = spec.filter {
        sql.push_str(" AND ");
        sql.push_str(filter);
    }
    sql.push_str(" ORDER BY t.rowid LIMIT ?2");
    sql
}

/// A row read for the walk.
struct Row {
    rowid: i64,
    workspace: Vec<u8>,
    project: Vec<u8>,
    record: String,
    values: Vec<Option<String>>,
    page: Option<PageRow>,
}

struct PageRow {
    is_latest: bool,
    id: Vec<u8>,
    path_search: String,
}

/// Read the next batch, cut to [`BATCH_TEXT_BUDGET`]. The flag says whether
/// rows may remain after it.
fn read_rows(conn: &Connection, spec: &Spec, batch: &RedactBatch) -> StoreResult<(Vec<Row>, bool)> {
    let (ws, proj) = match batch.scope {
        Some((ws, proj)) => (Some(ws.as_bytes().to_vec()), Some(proj.as_bytes().to_vec())),
        None => (None, None),
    };
    let requested = i64::from(batch.limit.max(1));
    let sizes: Vec<i64> = {
        let mut stmt = conn.prepare_cached(&select_sql(spec, true))?;
        let args: [&dyn ToSql; 4] = [&batch.after, &requested, &ws, &proj];
        stmt.query_map(&args[..], |row| row.get::<_, i64>(1))?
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
        return Ok((Vec::new(), false));
    }
    let mut stmt = conn.prepare_cached(&select_sql(spec, false))?;
    let args: [&dyn ToSql; 4] = [&batch.after, &take, &ws, &proj];
    let width = spec.columns.len();
    let rows = stmt.query_map(&args[..], |row| {
        let record = match spec.record_kind {
            Record::Uuid => row
                .get::<_, Option<Vec<u8>>>(3)?
                .map_or_else(|| "-".to_string(), |b| uuid_text(&b)),
            Record::Text => row.get::<_, Option<String>>(3)?.unwrap_or_default(),
        };
        let mut values = Vec::with_capacity(width);
        for i in 0..width {
            values.push(row.get::<_, Option<String>>(4 + i)?);
        }
        let page = if spec.pages {
            Some(PageRow {
                is_latest: row.get::<_, i64>(4 + width)? != 0,
                id: row.get(5 + width)?,
                path_search: row.get::<_, Option<String>>(6 + width)?.unwrap_or_default(),
            })
        } else {
            None
        };
        Ok(Row {
            rowid: row.get(0)?,
            workspace: row.get(1)?,
            project: row.get(2)?,
            record,
            values,
            page,
        })
    })?;
    Ok((rows.collect::<Result<_, _>>()?, more))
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

/// Scan one batch and, when `apply`, rewrite the rows that gain a redaction.
///
/// `conn` must be a transaction when `apply` is set: the writer opens one per
/// batch so the read, the update and the derived indexes commit together.
/// [`RedactTable::LivePages`] is never rewritten here, whatever `apply` says.
///
/// # Errors
/// Propagates SQL errors; the caller's transaction rolls the batch back.
pub fn redact_stored_batch(
    conn: &Connection,
    batch: &RedactBatch,
    sanitizer: &Sanitizer,
    apply: bool,
) -> StoreResult<RedactBatchOutcome> {
    let spec = batch.table.spec();
    let (rows, more) = read_rows(conn, spec, batch)?;
    let mut outcome = RedactBatchOutcome {
        rows_scanned: rows.len() as u64,
        next_after: more.then(|| rows.last().map(|r| r.rowid)).flatten(),
        ..RedactBatchOutcome::default()
    };
    let apply = apply && batch.table != RedactTable::LivePages;
    let cjk_watermark = if apply {
        match batch.table {
            RedactTable::Observations => Some((
                "cjk_observations",
                crate::ops::load_backfill_watermark(conn, "cjk_observations")?,
            )),
            RedactTable::PageHistory => Some((
                "cjk_pages",
                crate::ops::load_backfill_watermark(conn, "cjk_pages")?,
            )),
            _ => None,
        }
    } else {
        None
    };

    let mut hits: BTreeMap<(Vec<u8>, Vec<u8>, String), RedactHit> = BTreeMap::new();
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
            if let Some(new) = scrub_column(sanitizer, *column, old) {
                let more = added_markers(old, &new);
                if more.is_empty() {
                    // Only control characters went: not a redaction, and
                    // rewriting for it would make every run report noise.
                    continue;
                }
                for (kind, n) in more {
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
                workspace_id: WorkspaceId::from_slice(&row.workspace)?,
                project_id: ProjectId::from_slice(&row.project)?,
                record: row.record.clone(),
                page_id,
                rows: 0,
                redactions: 0,
            });
        hit.rows += 1;
        hit.redactions += redactions;

        if apply {
            rewrite_row(conn, spec, &row, &changed)?;
        }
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
    outcome.hits = hits.into_values().collect();
    Ok(outcome)
}

fn rewrite_row(
    conn: &Connection,
    spec: &Spec,
    row: &Row,
    changed: &[(usize, String)],
) -> StoreResult<()> {
    let mut sets: Vec<String> = changed
        .iter()
        .enumerate()
        .map(|(n, (i, _))| format!("{} = ?{}", spec.columns[*i].name(), n + 2))
        .collect();
    let final_value = |i: usize| -> Option<&str> {
        changed
            .iter()
            .find(|(c, _)| *c == i)
            .map(|(_, v)| v.as_str())
            .or(row.values[i].as_deref())
    };
    let sha = if spec.pages {
        let body = final_value(1).unwrap_or_default();
        let digest: [u8; 32] = Sha256::digest(body.as_bytes()).into();
        sets.push(format!("body_sha256 = ?{}", changed.len() + 2));
        Some(digest)
    } else {
        None
    };
    let sql = format!(
        "UPDATE {} SET {} WHERE rowid = ?1",
        spec.table,
        sets.join(", ")
    );
    let mut args: Vec<&dyn ToSql> = vec![&row.rowid];
    for (_, value) in changed {
        args.push(value);
    }
    if let Some(sha) = &sha {
        args.push(sha);
    }
    conn.execute(&sql, &args[..])?;

    // Both CJK-indexed tables put `title` and `body` first. Their update
    // triggers drop the derived row only when one of those changed, so only
    // then is there a row to put back; the explicit delete keeps the insert
    // safe whichever way a trigger is written.
    let text_changed = changed.iter().any(|(i, _)| *i < 2);
    match spec.table {
        "observations" if text_changed => {
            conn.execute(
                "DELETE FROM observations_cjk_fts WHERE rowid = ?1",
                params![row.rowid],
            )?;
            crate::ops::index_observation_cjk(
                conn,
                row.rowid,
                final_value(0).unwrap_or_default(),
                final_value(1).unwrap_or_default(),
            )?;
        }
        "pages" => {
            if text_changed {
                let path_search = row.page.as_ref().map_or("", |p| p.path_search.as_str());
                conn.execute(
                    "DELETE FROM pages_cjk_fts WHERE rowid = ?1",
                    params![row.rowid],
                )?;
                crate::ops::index_page_cjk(
                    conn,
                    row.rowid,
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
    Ok(())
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
}
