//! Report credentials held by names, for a redaction run (#3279).
//!
//! Page paths, link targets, project and workstream names, harness ids and
//! account names are lookup keys: rewriting one would change what it points
//! at, so [`crate::redact`] leaves them alone. A credential in one of them is
//! still stored, so a run looks for it here and says which column holds it
//! instead of calling itself complete.

use ai_memory_core::{ProjectId, Sanitizer, WorkspaceId};
use rusqlite::{Connection, params};

use crate::StoreResult;
use crate::redact_coverage::{REDACT_EXCLUDED_COLUMNS, reason};

/// Rows of one column whose name carries a credential. Never the name.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RedactNameMatch {
    /// The table.
    pub table: &'static str,
    /// The column.
    pub column: &'static str,
    /// Rows that hold a matching name.
    pub rows: u64,
}

/// Why a column counts as a name. The other exclusions (ids, digests,
/// vectors, closed vocabularies, sign-in records) hold no text a person or an
/// agent chose.
const NAME_REASONS: &[&str] = &[
    reason::ACTOR,
    reason::KEY,
    reason::PATH,
    reason::SCOPE,
    reason::PROVIDER,
    reason::NATIVE,
];

/// A row that carries its own project.
const OWN: &str = "t.workspace_id = ?1 AND t.project_id = ?2";
/// A row that belongs to a page, a session or a workstream.
const PAGE: &str =
    "t.page_id IN (SELECT id FROM pages WHERE workspace_id = ?1 AND project_id = ?2)";
const SESSION: &str =
    "t.session_id IN (SELECT id FROM sessions WHERE workspace_id = ?1 AND project_id = ?2)";
const WORKSTREAM: &str =
    "t.workstream_id IN (SELECT id FROM workstreams WHERE workspace_id = ?1 AND project_id = ?2)";

/// The rows of `table` that belong to one project, or `None` for a table no
/// project owns, which only a run over every project reads.
fn project_scope(table: &str) -> Option<&'static str> {
    Some(match table {
        "auto_improve_proposals"
        | "auto_improve_rejections"
        | "auto_improve_runs"
        | "handoffs"
        | "pages"
        | "profile_candidates"
        | "profile_entry_ledger"
        | "query_page_signals"
        | "sessions"
        | "wiki_file_fingerprints"
        | "workstreams" => OWN,
        "page_abstract_embeddings" | "page_access" | "page_embeddings" | "page_evidence" => PAGE,
        "session_usage" | "token_call_tools" | "token_calls" => SESSION,
        "managed_runs" | "workstream_events" | "workstream_native_sessions" => WORKSTREAM,
        // Both ends, as the text walk scopes a message.
        "agent_messages" => {
            "((t.to_workspace_id = ?1 AND t.to_project_id = ?2) \
              OR (t.from_workspace_id = ?1 AND t.from_project_id = ?2))"
        }
        "agent_message_receipts" => {
            "t.message_id IN (SELECT id FROM agent_messages \
              WHERE (to_workspace_id = ?1 AND to_project_id = ?2) \
                 OR (from_workspace_id = ?1 AND from_project_id = ?2))"
        }
        "auto_improve_proposal_events" => {
            "t.proposal_id IN (SELECT id FROM auto_improve_proposals \
              WHERE workspace_id = ?1 AND project_id = ?2)"
        }
        "ingest_keys" => "?1 IS NOT NULL AND t.project_id = ?2",
        "links" => {
            "t.from_page_id IN (SELECT id FROM pages WHERE workspace_id = ?1 AND project_id = ?2)"
        }
        "projects" => "t.workspace_id = ?1 AND t.id = ?2",
        "retrieval_history_hits" => {
            "t.history_id IN (SELECT id FROM retrieval_history \
              WHERE workspace_id = ?1 AND project_id = ?2)"
        }
        "workspaces" => "t.id = ?1 AND ?2 IS NOT NULL",
        _ => return None,
    })
}

/// The `(table, column)` pairs read as names.
fn name_columns() -> impl Iterator<Item = (&'static str, &'static str)> {
    REDACT_EXCLUDED_COLUMNS
        .iter()
        .filter(|(_, _, why)| NAME_REASONS.contains(why))
        .map(|(table, column, _)| (*table, *column))
}

/// Count the names in `scope` that carry a credential, by table and column.
///
/// Uses [`Sanitizer::mask_name`], the check a new page path must pass, so an
/// ordinary name such as `ops/.aws-setup.md` does not count.
///
/// # Errors
/// Propagates SQL errors.
pub(crate) fn scan_names(
    conn: &Connection,
    scope: Option<(WorkspaceId, ProjectId)>,
    sanitizer: &Sanitizer,
) -> StoreResult<Vec<RedactNameMatch>> {
    let mut found = Vec::new();
    for (table, column) in name_columns() {
        let mut sql =
            format!("SELECT t.{column}, count(*) FROM {table} t WHERE typeof(t.{column}) = 'text'");
        let project = project_scope(table);
        match (scope, project) {
            (Some(_), Some(clause)) => sql.push_str(&format!(" AND {clause}")),
            (Some(_), None) => continue,
            (None, _) => {}
        }
        sql.push_str(&format!(" GROUP BY t.{column}"));
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = match scope {
            Some((ws, proj)) => stmt.query(params![ws.as_bytes(), proj.as_bytes()])?,
            None => stmt.query([])?,
        };
        let mut matched: u64 = 0;
        while let Some(row) = rows.next()? {
            let name: String = row.get(0)?;
            if sanitizer.mask_name(&name) != name {
                matched += u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0);
            }
        }
        if matched > 0 {
            found.push(RedactNameMatch {
                table,
                column,
                rows: matched,
            });
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table with no project clause is skipped by a scoped run, silently.
    /// Only account names may be: a new table has to say who owns its rows.
    #[test]
    fn every_name_table_but_the_accounts_can_be_scoped_to_a_project() {
        let mut unscoped: Vec<&str> = name_columns()
            .map(|(table, _)| table)
            .filter(|table| project_scope(table).is_none())
            .collect();
        unscoped.dedup();
        assert_eq!(unscoped, ["users"]);
    }
}
