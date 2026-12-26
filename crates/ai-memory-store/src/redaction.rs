//! Read-only search for credentials already stored (`ai-memory redact`).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use ai_memory_core::{ProjectId, RedactionTarget, WorkspaceId};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::error::StoreResult;

/// Columns that hold one-way hashes of credentials, never the credential.
const EXEMPT_COLUMNS: &[(&str, &str)] = &[
    ("users", "password_hash"),
    ("api_credential_pepper_state", "verifier"),
];

/// The `pages` columns an `--allow-text` review covers.
const REVIEWED_COLUMNS: &[&str] = &["title", "body", "frontmatter_json"];

/// A page version an operator wrote with `write-page --allow-text`. The rules
/// skip a stored row that still has exactly this body.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReviewedPage {
    /// Owning workspace.
    pub workspace_id: WorkspaceId,
    /// Owning project.
    pub project_id: ProjectId,
    /// Page path inside the project.
    pub path: String,
    /// Body as it was written.
    pub body: String,
}

/// Where a search found something. Holds no matched text.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionFindings {
    /// Matching rows per table; tables without a match are absent.
    pub tables: BTreeMap<String, u64>,
    /// Sessions that own a matching row.
    pub sessions: BTreeSet<String>,
    /// Pages with a matching row, superseded versions included.
    pub pages: BTreeSet<PageLocation>,
    /// Pages the rules matched but skipped as reviewed with `--allow-text`.
    pub reviewed_pages_skipped: u64,
}

/// One page, with its names masked wherever they hold what was searched for.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PageLocation {
    /// Workspace name.
    pub workspace: String,
    /// Project name.
    pub project: String,
    /// Page path.
    pub path: String,
}

/// The columns that say which session or page a table's row belongs to.
struct Locators {
    session: Option<usize>,
    page: Option<usize>,
}

impl Locators {
    fn of(table: &str, columns: &[String]) -> Self {
        let position = |name: &str| columns.iter().position(|column| column == name);
        Self {
            session: match table {
                "sessions" => position("id"),
                _ => position("session_id").or_else(|| position("from_session_id")),
            },
            page: match table {
                "pages" => position("id"),
                _ => position("page_id"),
            },
        }
    }
}

struct Search<'a> {
    target: &'a RedactionTarget,
    reviewed: &'a HashSet<ReviewedPage>,
    findings: RedactionFindings,
    page_ids: BTreeSet<Vec<u8>>,
    skipped_pages: BTreeSet<Vec<u8>>,
}

/// Search every ordinary table. The tables and columns come from the schema,
/// so one added later is searched without being listed here; full-text indexes
/// are derived from these and are not counted.
pub(crate) fn find(
    conn: &Connection,
    target: &RedactionTarget,
    reviewed: &HashSet<ReviewedPage>,
) -> StoreResult<RedactionFindings> {
    let mut search = Search {
        target,
        reviewed,
        findings: RedactionFindings::default(),
        page_ids: BTreeSet::new(),
        skipped_pages: BTreeSet::new(),
    };
    for table in &ordinary_tables(conn)? {
        search.table(conn, table)?;
    }
    search.finish(conn)
}

/// Every table that stores data of its own: no views, virtual or shadow tables.
fn ordinary_tables(conn: &Connection) -> StoreResult<Vec<String>> {
    let tables = conn
        .prepare(
            "SELECT name FROM pragma_table_list \
             WHERE schema = 'main' AND type = 'table' \
               AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
               AND name <> 'refinery_schema_history' \
             ORDER BY name",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(tables)
}

/// The stored columns of `table`. `pragma_table_info` leaves generated columns
/// out: they are copies of the others, and would count against a reviewed page.
fn stored_columns(conn: &Connection, table: &str) -> StoreResult<Vec<String>> {
    let columns = conn
        .prepare("SELECT name FROM pragma_table_info(?1)")?
        .query_map([table], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(columns)
}

impl Search<'_> {
    fn table(&mut self, conn: &Connection, table: &str) -> StoreResult<()> {
        let columns = stored_columns(conn, table)?;
        let selected = columns
            .iter()
            .map(|column| format!("\"{column}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let mut statement = conn.prepare(&format!("SELECT {selected} FROM \"{table}\""))?;
        let locators = Locators::of(table, &columns);
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            if self.row_matches(table, &columns, row)? {
                self.record(table, &locators, row)?;
            }
        }
        Ok(())
    }

    /// Whether anything in `row` is a finding, once a review is accounted for.
    fn row_matches(&mut self, table: &str, columns: &[String], row: &Row<'_>) -> StoreResult<bool> {
        let mut matched = self.matching_columns(table, columns, row)?;
        if table == "pages" && !matched.is_empty() && self.is_reviewed(row)? {
            let before = matched.len();
            matched.retain(|column| !REVIEWED_COLUMNS.contains(column));
            if matched.len() < before {
                self.skipped_pages.insert(row.get("id")?);
            }
        }
        Ok(!matched.is_empty())
    }

    fn record(&mut self, table: &str, locators: &Locators, row: &Row<'_>) -> StoreResult<()> {
        *self.findings.tables.entry(table.to_owned()).or_default() += 1;
        if let Some(id) = row_id(row, locators.session)? {
            let session = uuid::Uuid::from_slice(&id)
                .map_or_else(|_| "unknown".to_owned(), |id| id.to_string());
            self.findings.sessions.insert(session);
        }
        if let Some(id) = row_id(row, locators.page)? {
            self.page_ids.insert(id);
        }
        Ok(())
    }

    fn matching_columns<'c>(
        &self,
        table: &str,
        columns: &'c [String],
        row: &Row<'_>,
    ) -> StoreResult<Vec<&'c str>> {
        let mut matched = Vec::new();
        for (index, column) in columns.iter().enumerate() {
            if EXEMPT_COLUMNS.contains(&(table, column.as_str())) {
                continue;
            }
            if let ValueRef::Text(text) = row.get_ref(index)?
                && self.target.matches(&String::from_utf8_lossy(text))
            {
                matched.push(column.as_str());
            }
        }
        Ok(matched)
    }

    // A known value is searched for everywhere: the operator has since learned
    // that it leaked, whatever an earlier review said.
    fn is_reviewed(&self, row: &Row<'_>) -> StoreResult<bool> {
        if !matches!(self.target, RedactionTarget::Rules(_)) || self.reviewed.is_empty() {
            return Ok(false);
        }
        Ok(self.reviewed.contains(&ReviewedPage {
            workspace_id: WorkspaceId::from_slice(&row.get::<_, Vec<u8>>("workspace_id")?)?,
            project_id: ProjectId::from_slice(&row.get::<_, Vec<u8>>("project_id")?)?,
            path: row.get("path")?,
            body: row.get("body")?,
        }))
    }

    fn finish(mut self, conn: &Connection) -> StoreResult<RedactionFindings> {
        let mut statement = conn.prepare(
            "SELECT w.name, p.name, pg.path FROM pages pg \
             JOIN workspaces w ON w.id = pg.workspace_id \
             JOIN projects p ON p.id = pg.project_id \
             WHERE pg.id = ?1",
        )?;
        for id in &self.page_ids {
            let location = statement
                .query_row([id], |row| masked_location(self.target, row))
                .optional()?;
            self.findings.pages.extend(location);
        }
        self.findings.reviewed_pages_skipped = self.skipped_pages.len() as u64;
        Ok(self.findings)
    }
}

fn masked_location(target: &RedactionTarget, row: &Row<'_>) -> rusqlite::Result<PageLocation> {
    Ok(PageLocation {
        workspace: target.mask(&row.get::<_, String>(0)?),
        project: target.mask(&row.get::<_, String>(1)?),
        path: target.mask(&row.get::<_, String>(2)?),
    })
}

fn row_id(row: &Row<'_>, index: Option<usize>) -> StoreResult<Option<Vec<u8>>> {
    Ok(match index {
        Some(index) => row.get(index)?,
        None => None,
    })
}
