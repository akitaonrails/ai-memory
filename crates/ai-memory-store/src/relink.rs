//! Re-resolve bare Markdown links when a page appears or disappears (#2954).
//!
//! A bare Markdown link on a nested page (`[x](b.md)` on `notes/a.md`) names
//! the project-root page `b.md` when it exists, else the page beside the
//! source (`notes/b.md`) when that one exists, else the root page
//! (`ai_memory_wiki::resolve_markdown_link_path`, #2839). The resolved path is
//! what the `links` row stores, so a page that appears or disappears later
//! can change what an already indexed link should point at. Without this
//! module the live graph kept whatever the source's write saw, and differed
//! from a clean reindex of the same Markdown.
//!
//! The writer connection carries TEMP triggers on `pages` that log every
//! change to whether a `(project_id, path)` has a latest row, with the state
//! it had before the transaction's first change to it. A page-mutating
//! operation calls [`settle`] in its own transaction, just before it commits:
//! the log is drained, the paths whose presence really changed pick the
//! source pages whose stored links could now resolve differently, and those
//! sources' links are re-extracted from their stored Markdown against the
//! pages that exist inside the same transaction (invariant 3). Each such
//! operation takes a [`Relinker`] parameter for it, which the writer passes
//! (invariant 12: the dependency is explicit). The worker
//! loop checks after every command that nothing was left in the log
//! ([`settle_leftovers`]), so a new page-mutating path that forgets to call
//! [`settle`] fails the test suite instead of silently skipping it.
//!
//! The candidate sources are bounded by the changed paths, never a rescan of
//! every page:
//!
//! - a removed path `P`: the latest nested pages with a same-project link
//!   stored as `P` (an indexed `to_path` lookup);
//! - an appeared path `P = D/rest`: for each directory prefix `D` of `P`, the
//!   latest pages directly in `D` with a link stored as `rest` (indexed by
//!   `to_path`, then filtered by directory), because a dangling root reading
//!   can now resolve beside them;
//! - an appeared path `P` that some live page `Q = X/P` ends with: the latest
//!   pages directly in `X` with a link stored as `Q`, because the new root page
//!   now wins over the page beside them. Finding those `Q` is an index-only
//!   range scan of the project's latest paths, one per appeared path, or a
//!   single one for a large batch;
//! - a page the transaction wrote (a new latest version of a nested page
//!   holding a Markdown link) or moved: that page alone, so links extracted
//!   before a concurrent session's page change cannot commit stale
//!   (invariant 16).
//!
//! Re-resolution never leaves the source page's project: candidates are
//! restricted to links with no workspace or project qualifier from latest
//! pages of the changed path's own project, and a candidate's links are
//! re-extracted with existence answered by that same project.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use ai_memory_core::{LinkTarget, PageId, PagePath, ProjectId, WorkspaceId};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreResult;

/// Derives a page's complete outgoing link set from its frontmatter and body,
/// the way every page write does. `page_exists` answers whether a page of the
/// source page's own project exists, which decides how a bare Markdown link
/// on a nested page resolves. The wiki crate installs its extractor on the
/// writer ([`crate::WriterHandle::install_link_extractor`]); the store cannot
/// parse Markdown itself.
pub type LinkExtractor =
    fn(&serde_json::Value, &str, &PagePath, &dyn Fn(&PagePath) -> bool) -> Vec<LinkTarget>;

/// Shared between a [`crate::WriterHandle`] and its worker thread.
pub(crate) type ExtractorSlot = Arc<OnceLock<LinkExtractor>>;

/// How a page-changing store operation re-resolves bare Markdown links
/// before it commits. Every `ops` function that can add, remove or move a
/// page takes one as a parameter, so none can be called without it. The
/// writer builds it from the extractor the wiki installed on it
/// ([`Relinker::from_slot`]); a store no wiki is attached to has none, and
/// then [`settle`] only clears the log, as links behaved before #2954.
#[derive(Clone, Copy)]
pub struct Relinker {
    extractor: Option<LinkExtractor>,
}

impl Relinker {
    /// The relinker of the writer owning `slot`.
    pub(crate) fn from_slot(slot: &ExtractorSlot) -> Self {
        Self {
            extractor: slot.get().copied(),
        }
    }
}

/// For tests that drive `ops` on a bare connection with no wiki attached.
#[cfg(test)]
pub(crate) const NO_RELINK: Relinker = Relinker { extractor: None };

/// The presence log and its triggers, created on the writer connection only.
/// TEMP objects belong to the connection, so the reader pool and any offline
/// connection never carry them. A non-latest row never decides whether a
/// path exists, so inserting or deleting one is not logged. `was_live` is the
/// state immediately before the row change; `INSERT OR IGNORE` keeps the
/// first one per path, which is the state before the transaction.
///
/// A new latest version of a nested page that holds a Markdown link is
/// itself re-linked too. Its links were extracted before the write, against
/// the files on disk; a page that another session created or removed in
/// between would otherwise leave them stale. Re-linking it at commit makes
/// every page's stored links follow from the pages the store holds, in the
/// writer's order. So does a latest row moving to another path or project,
/// since its bare links then resolve from a different place.
const PRESENCE_LOG_SQL: &str = "
CREATE TEMP TABLE IF NOT EXISTS ai_memory_page_presence (
    project_id BLOB NOT NULL,
    path       TEXT NOT NULL,
    was_live   INTEGER NOT NULL,
    PRIMARY KEY (project_id, path)
) WITHOUT ROWID;
CREATE TEMP TABLE IF NOT EXISTS ai_memory_relink_sources (
    page_id BLOB PRIMARY KEY NOT NULL
) WITHOUT ROWID;
CREATE TEMP TRIGGER IF NOT EXISTS ai_memory_page_presence_ai
AFTER INSERT ON main.pages WHEN new.is_latest = 1 BEGIN
    INSERT OR IGNORE INTO ai_memory_page_presence (project_id, path, was_live)
        VALUES (new.project_id, new.path, 0);
    INSERT OR IGNORE INTO ai_memory_relink_sources (page_id)
        SELECT new.id WHERE instr(new.path, '/') > 0
          AND (instr(new.body, '](') > 0 OR instr(new.body, ']:') > 0);
END;
CREATE TEMP TRIGGER IF NOT EXISTS ai_memory_page_presence_ad
AFTER DELETE ON main.pages WHEN old.is_latest = 1 BEGIN
    INSERT OR IGNORE INTO ai_memory_page_presence (project_id, path, was_live)
        VALUES (old.project_id, old.path, 1);
END;
CREATE TEMP TRIGGER IF NOT EXISTS ai_memory_page_presence_au
AFTER UPDATE OF is_latest, path, project_id ON main.pages
WHEN old.is_latest IS NOT new.is_latest
  OR old.path IS NOT new.path
  OR old.project_id IS NOT new.project_id
BEGIN
    INSERT OR IGNORE INTO ai_memory_page_presence (project_id, path, was_live)
        SELECT old.project_id, old.path, 1 WHERE old.is_latest = 1;
    INSERT OR IGNORE INTO ai_memory_page_presence (project_id, path, was_live)
        SELECT new.project_id, new.path, 0 WHERE new.is_latest = 1;
    INSERT OR IGNORE INTO ai_memory_relink_sources (page_id)
        SELECT new.id WHERE new.is_latest = 1
          AND (old.path IS NOT new.path OR old.project_id IS NOT new.project_id);
END;
";

/// Whether `conn` carries the presence log: only the writer connection does,
/// so a connection a test or an offline tool opened directly has nothing to
/// settle.
fn presence_log_installed(conn: &Connection) -> StoreResult<bool> {
    let mut stmt = conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM temp.sqlite_master \
         WHERE type = 'table' AND name = 'ai_memory_page_presence')",
    )?;
    Ok(stmt.query_row([], |row| row.get(0))?)
}

/// Create the presence log on the writer connection.
pub(crate) fn install_presence_log(conn: &Connection) -> StoreResult<()> {
    conn.execute_batch(PRESENCE_LOG_SQL)?;
    Ok(())
}

/// Drain the presence log and re-extract the links of every source page
/// whose bare Markdown links could now resolve differently. Call it inside
/// the transaction that changed the pages, just before it commits. Without
/// an installed extractor (a store no wiki is attached to) the log is only
/// cleared, which is how links behaved before.
pub(crate) fn settle(conn: &Connection, relink: Relinker) -> StoreResult<()> {
    if !presence_log_installed(conn)? {
        return Ok(());
    }
    let changes: Vec<(Vec<u8>, String, bool)> = {
        let mut stmt = conn.prepare_cached(
            "SELECT project_id, path, was_live FROM temp.ai_memory_page_presence",
        )?;
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?
    };
    let forced: Vec<Vec<u8>> = {
        let mut stmt = conn.prepare_cached("SELECT page_id FROM temp.ai_memory_relink_sources")?;
        stmt.query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?
    };
    if changes.is_empty() && forced.is_empty() {
        return Ok(());
    }
    conn.execute_batch(
        "DELETE FROM temp.ai_memory_page_presence; DELETE FROM temp.ai_memory_relink_sources;",
    )?;
    let Some(extract) = relink.extractor else {
        return Ok(());
    };

    let mut sources: BTreeSet<Vec<u8>> = forced.into_iter().collect();
    let mut by_project: BTreeMap<Vec<u8>, PresenceChanges> = BTreeMap::new();
    for (project, path, was_live) in changes {
        let entry = by_project.entry(project).or_default();
        if was_live {
            entry.was_live.push(path);
        } else {
            entry.was_absent.push(path);
        }
    }
    for (project, changes) in by_project {
        let project_id = ProjectId::from_slice(&project)?;
        let workspace: Option<Vec<u8>> = conn
            .query_row(
                "SELECT workspace_id FROM projects WHERE id = ?1",
                params![project],
                |row| row.get(0),
            )
            .optional()?;
        // A deleted project has no source pages left to re-link.
        let Some(workspace) = workspace else {
            continue;
        };
        let workspace_id = WorkspaceId::from_slice(&workspace)?;
        let scope = Scope {
            conn,
            workspace_id,
            project_id,
        };
        let mut appeared = BTreeSet::new();
        let mut removed = BTreeSet::new();
        for path in changes.was_live {
            if !scope.is_live(&path)? {
                removed.insert(path);
            }
        }
        for path in changes.was_absent {
            if scope.is_live(&path)? {
                appeared.insert(path);
            }
        }
        scope.candidate_sources(&appeared, &removed, &mut sources)?;
    }
    for source in sources {
        relink_source(conn, &PageId::from_slice(&source)?, extract)?;
    }
    Ok(())
}

/// The worker loop's contract check, run after every command: an operation
/// that changed which pages exist must have called [`settle`] before it
/// committed. One that did not is a bug (its links commit apart from its
/// pages); debug builds fail on it, release builds log it and re-link in a
/// transaction of their own so the graph still converges.
pub(crate) fn settle_leftovers(conn: &mut Connection, relink: Relinker) -> StoreResult<()> {
    if !presence_log_installed(conn)? {
        return Ok(());
    }
    let pending: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM temp.ai_memory_page_presence) \
             OR EXISTS(SELECT 1 FROM temp.ai_memory_relink_sources)",
        [],
        |row| row.get(0),
    )?;
    if !pending {
        return Ok(());
    }
    tracing::error!(
        "a writer command changed which pages exist without re-resolving bare Markdown links"
    );
    debug_assert!(
        false,
        "a writer command changed page presence without calling relink::settle"
    );
    let tx = conn.transaction()?;
    settle(&tx, relink)?;
    tx.commit()?;
    Ok(())
}

/// Up to this many appeared paths, the pages ending in each are found by
/// their own scan inside SQLite; past it, one scan read in Rust is cheaper.
const PER_PATH_SUFFIX_SCANS: usize = 16;

#[derive(Default)]
struct PresenceChanges {
    was_live: Vec<String>,
    was_absent: Vec<String>,
}

struct Scope<'c> {
    conn: &'c Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
}

impl Scope<'_> {
    fn is_live(&self, path: &str) -> StoreResult<bool> {
        page_is_live(self.conn, &self.workspace_id, &self.project_id, path)
    }

    fn candidate_sources(
        &self,
        appeared: &BTreeSet<String>,
        removed: &BTreeSet<String>,
        out: &mut BTreeSet<Vec<u8>>,
    ) -> StoreResult<()> {
        // A link stored as a removed path may now resolve to the other
        // reading. One stored as an appeared path already named it: the new
        // page was absent, so no bare link could have resolved beside it.
        for path in removed {
            self.sources_linking(path, None, out)?;
        }
        // A link stored as `rest` from a page in `dir` read a missing root
        // page; `dir/rest` existing now makes it resolve beside the source.
        for path in appeared {
            for (dir, rest) in splits(path) {
                self.sources_linking(rest, Some(dir), out)?;
            }
        }
        if appeared.is_empty() {
            return Ok(());
        }
        // A link stored as `dir/P` from a page in `dir` resolved beside the
        // source because root `P` was missing; root `P` now wins. The live
        // pages ending in `/P` are found by an index-only range scan over the
        // project's latest paths: one per appeared path, compared in SQLite,
        // or a single pass for a large batch.
        let nested: Vec<String> = if appeared.len() <= PER_PATH_SUFFIX_SCANS {
            let mut stmt = self.conn.prepare_cached(
                "SELECT path FROM pages \
                 WHERE workspace_id = ?1 AND project_id = ?2 AND is_latest = 1 \
                   AND length(path) > length(?3) \
                   AND substr(path, length(path) - length(?3)) = '/' || ?3",
            )?;
            let mut nested = Vec::new();
            for path in appeared {
                let rows = stmt.query_map(
                    params![
                        self.workspace_id.as_bytes(),
                        self.project_id.as_bytes(),
                        path
                    ],
                    |row| row.get(0),
                )?;
                for row in rows {
                    nested.push(row?);
                }
            }
            nested
        } else {
            let mut stmt = self.conn.prepare_cached(
                "SELECT path FROM pages \
                 WHERE workspace_id = ?1 AND project_id = ?2 AND is_latest = 1 \
                   AND instr(path, '/') > 0",
            )?;
            stmt.query_map(
                params![self.workspace_id.as_bytes(), self.project_id.as_bytes()],
                |row| row.get(0),
            )?
            .collect::<Result<_, _>>()?
        };
        for live in &nested {
            for (dir, rest) in splits(live) {
                if appeared.contains(rest) {
                    self.sources_linking(live, Some(dir), out)?;
                }
            }
        }
        Ok(())
    }

    /// Latest nested pages of this project with an unqualified link stored as
    /// `to_path`, limited to the pages directly in `dir` when given. A page
    /// at the project root reads every bare link from the root, whatever
    /// exists, so it is never a candidate.
    fn sources_linking(
        &self,
        to_path: &str,
        dir: Option<&str>,
        out: &mut BTreeSet<Vec<u8>>,
    ) -> StoreResult<()> {
        let mut stmt = self.conn.prepare_cached(
            // CROSS JOIN keeps `links` the outer loop, read through its
            // `to_path` index; left to itself the planner walked the whole
            // project's pages and probed each one's links.
            "SELECT DISTINCT s.id, s.path FROM links l \
             CROSS JOIN pages s ON s.id = l.from_page_id \
             WHERE l.to_path = ?1 AND l.to_workspace IS NULL AND l.to_project IS NULL \
               AND s.workspace_id = ?2 AND s.project_id = ?3 AND s.is_latest = 1",
        )?;
        let rows = stmt.query_map(
            params![
                to_path,
                self.workspace_id.as_bytes(),
                self.project_id.as_bytes()
            ],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
        )?;
        for row in rows {
            let (id, path) = row?;
            let Some((source_dir, _)) = path.rsplit_once('/') else {
                continue;
            };
            if dir.is_none_or(|dir| dir == source_dir) {
                out.insert(id);
            }
        }
        Ok(())
    }
}

/// Every `(directory, rest)` split of `path` at a `/`.
fn splits(path: &str) -> impl Iterator<Item = (&str, &str)> {
    path.match_indices('/')
        .map(move |(at, _)| (&path[..at], &path[at + 1..]))
}

fn page_is_live(
    conn: &Connection,
    workspace_id: &WorkspaceId,
    project_id: &ProjectId,
    path: &str,
) -> StoreResult<bool> {
    let mut stmt = conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM pages \
         WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 AND is_latest = 1)",
    )?;
    Ok(stmt.query_row(
        params![workspace_id.as_bytes(), project_id.as_bytes(), path],
        |row| row.get(0),
    )?)
}

struct StoredSource {
    workspace: Vec<u8>,
    project: Vec<u8>,
    path: String,
    body: String,
    frontmatter: String,
}

/// Replace the links of the latest page `id` with the ones its stored
/// Markdown yields against the pages of its project that exist now.
fn relink_source(conn: &Connection, id: &PageId, extract: LinkExtractor) -> StoreResult<()> {
    let Some((workspace_id, project_id, links)) = derive_stored_links(conn, id, extract)? else {
        return Ok(());
    };
    crate::ops::replace_page_links(conn, id, &workspace_id, &project_id, &links)
}

/// The links the latest page `id`'s stored Markdown yields against the pages
/// of its project that exist now, with the page's scope. `None` when `id` is
/// not a latest page.
fn derive_stored_links(
    conn: &Connection,
    id: &PageId,
    extract: LinkExtractor,
) -> StoreResult<Option<(WorkspaceId, ProjectId, Vec<LinkTarget>)>> {
    let row = conn
        .query_row(
            "SELECT workspace_id, project_id, path, body, frontmatter_json FROM pages \
             WHERE id = ?1 AND is_latest = 1",
            params![id.as_bytes()],
            |row| {
                Ok(StoredSource {
                    workspace: row.get(0)?,
                    project: row.get(1)?,
                    path: row.get(2)?,
                    body: row.get(3)?,
                    frontmatter: row.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(source) = row else {
        return Ok(None);
    };
    let workspace_id = WorkspaceId::from_slice(&source.workspace)?;
    let project_id = ProjectId::from_slice(&source.project)?;
    let path = PagePath::new(source.path)?;
    let frontmatter: serde_json::Value = serde_json::from_str(&source.frontmatter)?;
    let body = source.body;
    let failure = RefCell::new(None);
    let exists = |candidate: &PagePath| {
        page_is_live(conn, &workspace_id, &project_id, candidate.as_str()).unwrap_or_else(|e| {
            failure.borrow_mut().get_or_insert(e);
            false
        })
    };
    let links = extract(&frontmatter, &body, &path, &exists);
    if let Some(e) = failure.into_inner() {
        return Err(e);
    }
    Ok(Some((workspace_id, project_id, links)))
}

/// Rows a link refresh removed from and added to one page's stored links.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LinkDelta {
    pub(crate) removed: u64,
    pub(crate) added: u64,
}

impl LinkDelta {
    fn changed(self) -> bool {
        self.removed > 0 || self.added > 0
    }
}

/// What identifies a stored link row of one page: the `links` primary key
/// without `from_page_id`. `to_page_id` is left out: it follows from these
/// and the pages that exist, and the page-change paths keep it current.
type LinkRowKey = (Option<String>, Option<String>, String, String);

/// Re-derive the links of the latest page `id` from its stored Markdown and
/// replace its stored rows only when the derived set differs from them, so a
/// page whose links are already current costs reads and no write.
fn refresh_source(
    conn: &Connection,
    id: &PageId,
    extract: LinkExtractor,
) -> StoreResult<LinkDelta> {
    let Some((workspace_id, project_id, links)) = derive_stored_links(conn, id, extract)? else {
        return Ok(LinkDelta::default());
    };
    let derived: BTreeSet<LinkRowKey> = links.iter().map(crate::ops::link_row_key).collect();
    let stored: BTreeSet<LinkRowKey> = {
        let mut stmt = conn.prepare_cached(
            "SELECT to_workspace, to_project, to_path, link_type FROM links \
             WHERE from_page_id = ?1",
        )?;
        stmt.query_map(params![id.as_bytes()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<Result<_, _>>()?
    };
    let delta = LinkDelta {
        removed: stored.difference(&derived).count() as u64,
        added: derived.difference(&stored).count() as u64,
    };
    if delta.changed() {
        crate::ops::replace_page_links(conn, id, &workspace_id, &project_id, &links)?;
    }
    Ok(delta)
}

/// Refresh the stored links of `id`, a page an unchanged write left as it
/// was, when the installed extractor now derives a different set from its
/// stored Markdown (a scanner change since the page was indexed, #3041).
/// Without an installed extractor nothing happens.
pub(crate) fn refresh_unchanged(
    conn: &Connection,
    id: &PageId,
    relink: Relinker,
) -> StoreResult<()> {
    if let Some(extract) = relink.extractor {
        refresh_source(conn, id, extract)?;
    }
    Ok(())
}

/// The `backfill_watermarks` row (V104) holding the version of the link
/// scanner every latest page's stored links were last derived with. The
/// table maps a name to an integer, which is all a version needs, so the
/// marker costs no migration.
const LINK_INDEX_VERSION_KEY: &str = "link_index_scanner_version";

/// The link-scanner version the stored link rows were last repaired to,
/// `None` on a store that has never recorded one.
pub(crate) fn link_index_version(conn: &Connection) -> StoreResult<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT max_rowid FROM backfill_watermarks WHERE name = ?1",
            params![LINK_INDEX_VERSION_KEY],
            |row| row.get(0),
        )
        .optional()?)
}

/// Record that every latest page's links were derived with scanner `version`.
pub(crate) fn mark_link_index_version(conn: &Connection, version: i64) -> StoreResult<()> {
    conn.execute(
        "INSERT INTO backfill_watermarks (name, max_rowid) VALUES (?1, ?2) \
         ON CONFLICT (name) DO UPDATE SET max_rowid = excluded.max_rowid",
        params![LINK_INDEX_VERSION_KEY, version],
    )?;
    Ok(())
}

/// One batch of the stored-link repair ([`repair_link_index_batch`]).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LinkRepairBatch {
    /// Latest pages whose links were re-derived.
    pub scanned: u64,
    /// Pages whose stored link rows were replaced.
    pub changed: u64,
    /// Link rows removed across the changed pages.
    pub rows_removed: u64,
    /// Link rows added across the changed pages.
    pub rows_added: u64,
    /// Pages skipped because their stored row could not be read or their
    /// links could not be rewritten; each is logged.
    pub failed: u64,
    /// Where the next batch starts, `None` once the scan reached the end.
    pub next: Option<LinkRepairCursor>,
}

/// Opaque resume point of the stored-link repair: the last page id a batch
/// read, kept as raw bytes so a malformed id cannot stop the walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRepairCursor(Vec<u8>);

/// Re-derive the stored links of up to `limit` latest pages ordered by id,
/// starting after `after`, in one transaction, rewriting only the pages
/// whose derived set differs from their stored rows (#3041).
///
/// Pages are walked by id rather than rowid: a `VACUUM` between batches can
/// renumber `pages` rowids, never ids. A page written after the scan passed
/// its id was indexed by the current scanner, so missing it is harmless.
/// Each page runs inside its own savepoint, so a page that fails is rolled
/// back, logged and counted, and the batch goes on.
///
/// # Errors
/// [`StoreError::InvalidState`](crate::StoreError::InvalidState) when no link
/// extractor is installed (no wiki attached), or the SQL error of the batch.
pub(crate) fn repair_link_index_batch(
    conn: &mut Connection,
    relink: Relinker,
    after: Option<&LinkRepairCursor>,
    limit: usize,
) -> StoreResult<LinkRepairBatch> {
    let Some(extract) = relink.extractor else {
        return Err(crate::StoreError::InvalidState(
            "link index repair needs the wiki's link extractor".into(),
        ));
    };
    let limit = limit.max(1);
    let tx = conn.transaction()?;
    let ids: Vec<Vec<u8>> = {
        let mut stmt = tx.prepare_cached(
            "SELECT id FROM pages WHERE is_latest = 1 AND id > ?1 ORDER BY id LIMIT ?2",
        )?;
        // An empty blob sorts before every id.
        let from: &[u8] = after.map_or(&[], |cursor| cursor.0.as_slice());
        stmt.query_map(
            params![from, i64::try_from(limit).unwrap_or(i64::MAX)],
            |row| row.get(0),
        )?
        .collect::<Result<_, _>>()?
    };
    let mut batch = LinkRepairBatch::default();
    for raw in &ids {
        batch.scanned += 1;
        tx.execute_batch("SAVEPOINT link_index_repair_page")?;
        let outcome = PageId::from_slice(raw)
            .map_err(Into::into)
            .and_then(|id| refresh_source(&tx, &id, extract));
        match outcome {
            Ok(delta) => {
                tx.execute_batch("RELEASE link_index_repair_page")?;
                if delta.changed() {
                    batch.changed += 1;
                    batch.rows_removed += delta.removed;
                    batch.rows_added += delta.added;
                }
            }
            Err(error) => {
                tx.execute_batch(
                    "ROLLBACK TO link_index_repair_page; RELEASE link_index_repair_page",
                )?;
                batch.failed += 1;
                let path: Option<String> = tx
                    .query_row(
                        "SELECT path FROM pages WHERE id = ?1",
                        params![raw],
                        |row| row.get(0),
                    )
                    .optional()
                    .ok()
                    .flatten();
                tracing::warn!(
                    page = path.as_deref().unwrap_or("?"),
                    %error,
                    "link index repair skipped a page; it is retried at the next start"
                );
            }
        }
    }
    tx.commit()?;
    if ids.len() == limit {
        batch.next = ids.last().cloned().map(LinkRepairCursor);
    }
    Ok(batch)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use ai_memory_core::{NewPage, Tier};
    use tempfile::TempDir;

    use super::*;
    use crate::ops::{get_or_create_project, get_or_create_workspace, upsert_page};

    thread_local! {
        static EXTRACTIONS: Cell<usize> = const { Cell::new(0) };
    }

    /// Reads each `bare:<target>` word as a bare Markdown link, root first,
    /// then beside the page, then the root, and counts its calls.
    fn test_extractor(
        _frontmatter: &serde_json::Value,
        body: &str,
        page: &PagePath,
        page_exists: &dyn Fn(&PagePath) -> bool,
    ) -> Vec<LinkTarget> {
        EXTRACTIONS.with(|count| count.set(count.get() + 1));
        let dir = page.as_str().rsplit_once('/').map(|(dir, _)| dir);
        body.split_whitespace()
            .filter_map(|word| word.strip_prefix("bare:"))
            .map(|target| {
                let root = PagePath::new(target).unwrap();
                let path = match dir {
                    Some(dir) if !page_exists(&root) => {
                        let beside = PagePath::new(format!("{dir}/{target}")).unwrap();
                        if page_exists(&beside) { beside } else { root }
                    }
                    _ => root,
                };
                LinkTarget {
                    workspace: None,
                    project: None,
                    path,
                    relation: None,
                }
            })
            .collect()
    }

    const RELINK: Relinker = Relinker {
        extractor: Some(test_extractor),
    };

    fn writer_conn() -> (TempDir, Connection, WorkspaceId, ProjectId) {
        let tmp = TempDir::new().unwrap();
        let mut conn = Connection::open(tmp.path().join("test.sqlite")).unwrap();
        conn.pragma_update(None, "journal_mode", "MEMORY").unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::migrations::run(&mut conn).unwrap();
        let ws = get_or_create_workspace(&mut conn, "default").unwrap();
        let proj = get_or_create_project(&mut conn, &ws, "scratch", None).unwrap();
        install_presence_log(&conn).unwrap();
        (tmp, conn, ws, proj)
    }

    fn page(ws: WorkspaceId, proj: ProjectId, path: &str, body: &str) -> NewPage {
        let path = PagePath::new(path).unwrap();
        let links = test_extractor(&serde_json::json!({}), body, &path, &|_| false);
        NewPage {
            workspace_id: ws,
            project_id: proj,
            path,
            title: "t".into(),
            body: body.into(),
            tier: Tier::Semantic,
            frontmatter_json: serde_json::json!({}),
            pinned: false,
            links,
            author_id: None,
            expires_at: None,
            entities: Vec::new(),
            evidence: Vec::new(),
            trust_class: None,
        }
    }

    fn stored_targets(conn: &Connection, path: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT l.to_path FROM links l JOIN pages s ON s.id = l.from_page_id \
                 WHERE s.path = ?1 AND s.is_latest = 1 ORDER BY 1",
            )
            .unwrap();
        stmt.query_map(params![path], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// The bound: a rewrite of a page that already existed changes no page's
    /// presence and re-extracts nothing, however many pages link to it; an
    /// appearance re-extracts only the source whose reading it changes.
    #[test]
    fn only_a_presence_change_re_extracts_and_only_its_dependents() {
        let (_tmp, mut conn, ws, proj) = writer_conn();
        upsert_page(
            &mut conn,
            &page(ws, proj, "notes/a.md", "bare:b.md"),
            RELINK,
        )
        .unwrap();
        upsert_page(
            &mut conn,
            &page(ws, proj, "notes/other.md", "bare:z.md"),
            RELINK,
        )
        .unwrap();
        assert_eq!(stored_targets(&conn, "notes/a.md"), ["b.md"]);
        upsert_page(&mut conn, &page(ws, proj, "notes/b.md", "sibling"), RELINK).unwrap();
        assert_eq!(stored_targets(&conn, "notes/a.md"), ["notes/b.md"]);

        let rewrite = page(ws, proj, "notes/b.md", "sibling v2");
        EXTRACTIONS.with(|count| count.set(0));
        upsert_page(&mut conn, &rewrite, RELINK).unwrap();
        assert_eq!(
            EXTRACTIONS.with(Cell::get),
            0,
            "a supersession is not a presence change"
        );

        let root = page(ws, proj, "b.md", "root");
        EXTRACTIONS.with(|count| count.set(0));
        upsert_page(&mut conn, &root, RELINK).unwrap();
        assert_eq!(
            EXTRACTIONS.with(Cell::get),
            1,
            "only notes/a.md depends on b.md"
        );
        assert_eq!(stored_targets(&conn, "notes/a.md"), ["b.md"]);
        assert_eq!(stored_targets(&conn, "notes/other.md"), ["z.md"]);
    }

    /// Invariant 16: a write whose links were extracted before another
    /// session created the page beside it commits the links the pages
    /// in the store give, not the stale ones it was handed.
    #[test]
    fn a_write_with_links_extracted_before_a_concurrent_page_change_commits_current_links() {
        let (_tmp, mut conn, ws, proj) = writer_conn();
        // Extracted while notes/b.md did not exist yet.
        let stale = page(ws, proj, "notes/a.md", "bare:b.md [md](b.md)");
        let reference = page(ws, proj, "notes/ref.md", "bare:b.md [md]\n\n[md]: b.md");
        assert_eq!(stale.links[0].path.as_str(), "b.md");
        assert_eq!(reference.links[0].path.as_str(), "b.md");
        upsert_page(&mut conn, &page(ws, proj, "notes/b.md", "sibling"), RELINK).unwrap();
        upsert_page(&mut conn, &stale, RELINK).unwrap();
        upsert_page(&mut conn, &reference, RELINK).unwrap();
        assert_eq!(stored_targets(&conn, "notes/a.md"), ["notes/b.md"]);
        assert_eq!(stored_targets(&conn, "notes/ref.md"), ["notes/b.md"]);
    }

    /// The contract the worker loop enforces: a page change committed
    /// without [`settle`] is caught after the command.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "without calling relink::settle")]
    fn an_unsettled_presence_change_fails_the_writer_contract() {
        let (_tmp, mut conn, ws, proj) = writer_conn();
        upsert_page(&mut conn, &page(ws, proj, "notes/b.md", "sibling"), RELINK).unwrap();
        conn.execute(
            "UPDATE pages SET is_latest = 0 WHERE path = 'notes/b.md'",
            [],
        )
        .unwrap();
        settle_leftovers(&mut conn, RELINK).unwrap();
    }
}
