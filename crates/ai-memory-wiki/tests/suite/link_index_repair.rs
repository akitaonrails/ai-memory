//! Upgrade repair of link rows an older link scanner recorded (#3041).
//!
//! Before #3041 the link index scanned Markdown line by line and recorded
//! wikilinks inside an indented code block, a fence inside a blockquote and
//! an inline code span crossing a line break. An unchanged page is never
//! re-indexed, so those rows outlived the fix. These tests build a store
//! the way such an install left it (current pages plus the rows the old
//! scanner added, and no recorded scanner version) and check that the
//! startup repair removes exactly those rows, once, and resumes after an
//! interrupted pass.

use std::collections::BTreeMap;
use std::path::Path;

use ai_memory_core::{ActorContext, GLOBAL_SCOPE_PROJECT, PagePath, ProjectId, Tier, WorkspaceId};
use ai_memory_store::Store;
use ai_memory_wiki::{LINK_SCANNER_VERSION, Wiki, WritePageRequest};
use rusqlite::{Connection, params};
use tempfile::TempDir;

/// Prose links to `notes/target` and `notes/plain`, and three wikilinks the
/// old line scanner read as links although each sits in code.
const CODE_BODY: &str = "\
See [[notes/target]] for the overview.

    [[notes/in-indented-code]]

> ```
> [[notes/in-quoted-fence]]
> ```

A span `starts here
[[notes/in-split-span]]` and ends.

- item
    - nested item links [[notes/plain]]
";

/// Rows the pre-#3041 scanner stored for [`CODE_BODY`] beyond the prose ones.
const STALE_TARGETS: [&str; 3] = [
    "notes/in-indented-code.md",
    "notes/in-quoted-fence.md",
    "notes/in-split-span.md",
];

struct Fixture {
    _tmp: TempDir,
    store: Store,
    wiki: Wiki,
    /// The pages holding code links, as `(workspace, project, path)`.
    code_pages: Vec<(WorkspaceId, ProjectId, &'static str)>,
}

fn request(ws: WorkspaceId, proj: ProjectId, path: &str, body: &str) -> WritePageRequest {
    WritePageRequest {
        workspace_id: ws,
        project_id: proj,
        path: PagePath::new(path).unwrap(),
        frontmatter: serde_json::Value::Null,
        body: body.to_string(),
        tier: Tier::Semantic,
        pinned: false,
        title: None,
        admission_ctx: None,
        author_id: None,
        actor: ActorContext::anonymous(),
        evidence: Vec::new(),
        trust_class: None,
    }
}

/// Pages in a regular project, the `_global` scope and a second workspace,
/// written by the current scanner, then the rows the old one would have
/// added, with no scanner version recorded.
async fn upgraded_store() -> Fixture {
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
    let alpha = store
        .writer
        .get_or_create_project(ws, "alpha", None)
        .await
        .unwrap();
    let global = store
        .writer
        .get_or_create_project(ws, GLOBAL_SCOPE_PROJECT, None)
        .await
        .unwrap();
    let other_ws = store.writer.get_or_create_workspace("other").await.unwrap();
    let beta = store
        .writer
        .get_or_create_project(other_ws, "beta", None)
        .await
        .unwrap();

    let code_pages = vec![
        (ws, alpha, "notes/code.md"),
        (ws, global, "notes/shared-code.md"),
        (other_ws, beta, "notes/code.md"),
    ];
    for (w, p, path) in &code_pages {
        wiki.write_page(request(*w, *p, path, CODE_BODY))
            .await
            .unwrap();
    }
    for (w, p) in [(ws, alpha), (ws, global), (other_ws, beta)] {
        wiki.write_page(request(w, p, "notes/target.md", "Target page.\n"))
            .await
            .unwrap();
        wiki.write_page(request(
            w,
            p,
            "notes/plain.md",
            "Prose only, see [[notes/target]].\n",
        ))
        .await
        .unwrap();
    }
    // A superseded version whose own rows the repair must leave alone.
    wiki.write_page(request(
        ws,
        alpha,
        "notes/edited.md",
        "v1 [[notes/target]]\n",
    ))
    .await
    .unwrap();
    wiki.write_page(request(
        ws,
        alpha,
        "notes/edited.md",
        "v2 [[notes/plain]]\n",
    ))
    .await
    .unwrap();

    let conn = open(&store);
    for (w, p, path) in &code_pages {
        let id = latest_id(&conn, *w, *p, path);
        for target in STALE_TARGETS {
            conn.execute(
                "INSERT INTO links (from_page_id, to_page_id, to_workspace, to_project, to_path, link_type) \
                 VALUES (?1, NULL, NULL, NULL, ?2, 'references')",
                params![id, target],
            )
            .unwrap();
        }
    }
    // An install older than the repair never recorded a version.
    conn.execute(
        "DELETE FROM backfill_watermarks WHERE name = 'link_index_scanner_version'",
        [],
    )
    .unwrap();
    Fixture {
        _tmp: tmp,
        store,
        wiki,
        code_pages,
    }
}

fn open(store: &Store) -> Connection {
    let conn = Connection::open(store.db_path()).unwrap();
    conn.busy_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    conn
}

fn latest_id(conn: &Connection, ws: WorkspaceId, proj: ProjectId, path: &str) -> Vec<u8> {
    conn.query_row(
        "SELECT id FROM pages WHERE workspace_id = ?1 AND project_id = ?2 AND path = ?3 \
         AND is_latest = 1",
        params![ws.as_bytes(), proj.as_bytes(), path],
        |row| row.get(0),
    )
    .unwrap()
}

fn targets_of(conn: &Connection, id: &[u8]) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT to_path FROM links WHERE from_page_id = ?1 ORDER BY to_path")
        .unwrap();
    stmt.query_map(params![id], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn stale_rows(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM links WHERE to_path IN (?1, ?2, ?3)",
        params![STALE_TARGETS[0], STALE_TARGETS[1], STALE_TARGETS[2]],
        |row| row.get(0),
    )
    .unwrap()
}

fn recorded_version(conn: &Connection) -> Option<i64> {
    conn.query_row(
        "SELECT max_rowid FROM backfill_watermarks WHERE name = 'link_index_scanner_version'",
        [],
        |row| row.get(0),
    )
    .ok()
}

/// Every column of every page row, and every link row, in a stable order.
fn snapshot(conn: &Connection, table: &str) -> Vec<String> {
    let order = if table == "pages" {
        "rowid"
    } else {
        "from_page_id, to_path, link_type"
    };
    let mut stmt = conn
        .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
        .unwrap();
    let columns = stmt.column_count();
    stmt.query_map([], |row| {
        let mut out = String::new();
        for i in 0..columns {
            match row.get_ref(i)? {
                rusqlite::types::ValueRef::Text(text) => {
                    out.push_str(&String::from_utf8_lossy(text));
                }
                other => out.push_str(&format!("{other:?}")),
            }
            out.push('|');
        }
        Ok(out)
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// Every file under the wiki tree, `.git` included, with its bytes.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                stack.push(path);
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().display().to_string(),
                    std::fs::read(&path).unwrap(),
                );
            }
        }
    }
    out
}

/// Counts every insert into and delete from `links`, from any connection.
fn count_link_writes(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE test_link_writes (n INTEGER NOT NULL);
         INSERT INTO test_link_writes VALUES (0);
         CREATE TRIGGER test_links_ai AFTER INSERT ON links BEGIN
             UPDATE test_link_writes SET n = n + 1;
         END;
         CREATE TRIGGER test_links_ad AFTER DELETE ON links BEGIN
             UPDATE test_link_writes SET n = n + 1;
         END;",
    )
    .unwrap();
}

fn link_writes(conn: &Connection) -> i64 {
    conn.query_row("SELECT n FROM test_link_writes", [], |row| row.get(0))
        .unwrap()
}

#[tokio::test]
async fn upgrade_repair_drops_code_links_and_touches_nothing_else() {
    let f = upgraded_store().await;
    let conn = open(&f.store);
    assert_eq!(stale_rows(&conn), 9, "fixture: the old scanner's rows");
    let pages_before = snapshot(&conn, "pages");
    let links_before = snapshot(&conn, "links");
    let tree_before = tree(f.wiki.root());

    let summary = f.wiki.repair_link_index(|| false).await.unwrap();

    assert!(summary.recorded && !summary.already_current, "{summary:?}");
    assert_eq!(summary.changed, 3, "only the three code pages: {summary:?}");
    assert_eq!(summary.rows_removed, 9, "{summary:?}");
    assert_eq!(summary.rows_added, 0, "{summary:?}");
    assert_eq!(summary.failed, 0, "{summary:?}");
    assert_eq!(stale_rows(&conn), 0, "every code link row is gone");
    for (ws, proj, path) in &f.code_pages {
        assert_eq!(
            targets_of(&conn, &latest_id(&conn, *ws, *proj, path)),
            ["notes/plain.md", "notes/target.md"],
            "prose links stay, nested list item included ({path})"
        );
    }
    let stale: Vec<String> = links_before
        .iter()
        .filter(|row| STALE_TARGETS.iter().any(|t| row.contains(t)))
        .cloned()
        .collect();
    let mut expected_links = links_before.clone();
    expected_links.retain(|row| !stale.contains(row));
    assert_eq!(
        snapshot(&conn, "links"),
        expected_links,
        "no other link row changed, superseded versions' rows included"
    );
    assert_eq!(
        snapshot(&conn, "pages"),
        pages_before,
        "page rows untouched"
    );
    assert_eq!(
        tree(f.wiki.root()),
        tree_before,
        "files and git history untouched"
    );
    assert_eq!(recorded_version(&conn), Some(LINK_SCANNER_VERSION));
}

#[tokio::test]
async fn a_repaired_store_is_not_scanned_again_and_a_rescan_writes_nothing() {
    let f = upgraded_store().await;
    let conn = open(&f.store);
    assert!(f.wiki.repair_link_index(|| false).await.unwrap().recorded);
    count_link_writes(&conn);
    let links = snapshot(&conn, "links");

    let again = f.wiki.repair_link_index(|| false).await.unwrap();
    assert!(again.already_current, "{again:?}");
    assert_eq!((again.batches, again.scanned), (0, 0), "{again:?}");

    // Forget the version: a full rescan of current rows must still write
    // no link row.
    conn.execute(
        "DELETE FROM backfill_watermarks WHERE name = 'link_index_scanner_version'",
        [],
    )
    .unwrap();
    let rescan = f.wiki.repair_link_index(|| false).await.unwrap();
    assert!(rescan.recorded, "{rescan:?}");
    assert!(rescan.scanned >= 10, "{rescan:?}");
    assert_eq!(
        (rescan.changed, rescan.rows_removed, rescan.rows_added),
        (0, 0, 0)
    );
    assert_eq!(link_writes(&conn), 0, "an up-to-date page costs no write");
    assert_eq!(snapshot(&conn, "links"), links);
}

#[tokio::test]
async fn an_interrupted_repair_records_nothing_and_the_next_start_finishes_it() {
    let f = upgraded_store().await;
    let conn = open(&f.store);
    // Batches of one page; stop after the first batch, as a shutdown would.
    let polls = std::cell::Cell::new(0);
    let first = f
        .store
        .writer
        .repair_link_index(LINK_SCANNER_VERSION, 1, || {
            polls.set(polls.get() + 1);
            polls.get() > 1
        })
        .await
        .unwrap();
    assert!(first.cancelled && !first.recorded, "{first:?}");
    assert_eq!((first.batches, first.scanned), (1, 1), "{first:?}");
    assert_eq!(
        recorded_version(&conn),
        None,
        "an unfinished pass claims nothing"
    );
    assert_eq!(
        stale_rows(&conn),
        9 - i64::try_from(first.rows_removed).unwrap(),
        "the batch that ran committed"
    );

    count_link_writes(&conn);
    let second = f
        .store
        .writer
        .repair_link_index(LINK_SCANNER_VERSION, 2, || false)
        .await
        .unwrap();
    assert!(second.recorded, "{second:?}");
    assert_eq!(
        first.rows_removed + second.rows_removed,
        9,
        "no row is removed twice: {first:?} {second:?}"
    );
    assert_eq!(first.changed + second.changed, 3);
    assert!(
        second.batches > 1,
        "the pass spans several batches: {second:?}"
    );
    assert_eq!(stale_rows(&conn), 0);
    assert_eq!(recorded_version(&conn), Some(LINK_SCANNER_VERSION));
    // Rewriting a code page deletes its five rows and re-inserts its two
    // prose ones; the page the first pass repaired is not rewritten again.
    assert_eq!(
        link_writes(&conn),
        i64::try_from(second.changed * 7).unwrap(),
        "{second:?}"
    );
}

#[tokio::test]
async fn a_page_that_fails_keeps_the_version_unrecorded_until_it_is_repaired() {
    let f = upgraded_store().await;
    let conn = open(&f.store);
    let (ws, proj, path) = f.code_pages[0];
    let broken = latest_id(&conn, ws, proj, path);
    let frontmatter: String = conn
        .query_row(
            "SELECT frontmatter_json FROM pages WHERE id = ?1",
            params![broken],
            |row| row.get(0),
        )
        .unwrap();
    conn.execute(
        "UPDATE pages SET frontmatter_json = '{not json' WHERE id = ?1",
        params![broken],
    )
    .unwrap();

    let summary = f.wiki.repair_link_index(|| false).await.unwrap();
    assert_eq!(summary.failed, 1, "{summary:?}");
    assert!(!summary.recorded, "{summary:?}");
    assert_eq!(recorded_version(&conn), None);
    assert_eq!(summary.changed, 2, "the other pages are still repaired");
    assert_eq!(
        targets_of(&conn, &broken).len(),
        5,
        "the failed page's rows are left as they were"
    );

    conn.execute(
        "UPDATE pages SET frontmatter_json = ?1 WHERE id = ?2",
        params![frontmatter, broken],
    )
    .unwrap();
    let retry = f.wiki.repair_link_index(|| false).await.unwrap();
    assert!(retry.recorded, "{retry:?}");
    assert_eq!((retry.changed, retry.rows_removed), (1, 3), "{retry:?}");
    assert_eq!(stale_rows(&conn), 0);
    assert_eq!(recorded_version(&conn), Some(LINK_SCANNER_VERSION));
}

#[tokio::test]
async fn a_fresh_store_records_the_version_without_work() {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
    let summary = wiki.repair_link_index(|| false).await.unwrap();
    assert!(summary.recorded, "{summary:?}");
    assert_eq!(
        (summary.batches, summary.scanned, summary.changed),
        (1, 0, 0)
    );
    assert_eq!(recorded_version(&open(&store)), Some(LINK_SCANNER_VERSION));
    assert!(
        wiki.repair_link_index(|| false)
            .await
            .unwrap()
            .already_current
    );
}

/// A store a version-1 scanner already repaired is scanned again after a
/// scanner change (#3070): that scanner recorded a Markdown link
/// destination's character references verbatim, so `[R&D](notes/r&amp;d.md)`
/// pointed at `notes/r&amp;d.md` instead of the `notes/r&d.md` the web
/// renderer opens. The repair rewrites that row and records the new version.
#[tokio::test]
async fn a_scanner_version_bump_repairs_a_store_an_older_version_recorded() {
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
        .get_or_create_project(ws, "alpha", None)
        .await
        .unwrap();
    wiki.write_page(request(
        ws,
        proj,
        "index.md",
        "See [R&D](notes/r&amp;d.md) and [[notes/plain]].\n",
    ))
    .await
    .unwrap();

    let conn = open(&store);
    let id = latest_id(&conn, ws, proj, "index.md");
    assert_eq!(
        targets_of(&conn, &id),
        ["notes/plain.md", "notes/r&d.md"],
        "the current scanner decodes the reference"
    );
    // Leave the rows the version-1 scanner stored, and its recorded version.
    conn.execute(
        "UPDATE links SET to_path = 'notes/r&amp;d.md' WHERE from_page_id = ?1 \
         AND to_path = 'notes/r&d.md'",
        params![id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO backfill_watermarks (name, max_rowid) \
         VALUES ('link_index_scanner_version', 1) \
         ON CONFLICT (name) DO UPDATE SET max_rowid = excluded.max_rowid",
        [],
    )
    .unwrap();

    let summary = wiki.repair_link_index(|| false).await.unwrap();

    assert!(!summary.already_current, "{summary:?}");
    assert!(summary.recorded, "{summary:?}");
    assert_eq!(summary.changed, 1, "{summary:?}");
    assert_eq!(targets_of(&conn, &id), ["notes/plain.md", "notes/r&d.md"]);
    assert_eq!(recorded_version(&conn), Some(LINK_SCANNER_VERSION));
    const { assert!(LINK_SCANNER_VERSION > 1) };
}

/// A store the version-2 scanner repaired is scanned again for #3204: that
/// scanner read `[[decisions/wal\|WAL mode]]`, the form a table cell needs,
/// as a page named `decisions/wal\` and stored no row for it.
#[tokio::test]
async fn a_version_two_store_gains_the_table_cell_wikilink_on_repair() {
    repair_missing_link(
        2,
        "| Topic | Page |\n| --- | --- |\n| WAL | [[decisions/wal\\|WAL mode]] |\n\n\
         See [[notes/plain]].\n",
        "decisions/wal.md",
    )
    .await;
}

#[tokio::test]
async fn a_version_three_store_gains_an_escaped_markdown_link_on_repair() {
    repair_missing_link(
        3,
        r"[plan](decisions/plan\(draft\).md) and [[notes/plain]].",
        "decisions/plan(draft).md",
    )
    .await;
}

#[tokio::test]
async fn a_version_four_store_gains_reference_links_on_repair() {
    repair_missing_link(
        4,
        "[Plan][ref] and [[notes/plain]].\n\n[ref]: decisions/plan.md\n",
        "decisions/plan.md",
    )
    .await;
}

#[tokio::test]
async fn a_version_five_store_loses_links_from_html_comments_on_repair() {
    let f = upgraded_store().await;
    let conn = open(&f.store);
    let (ws, proj, _) = f.code_pages[0];
    let path = "decisions/cache.md";
    let body = "Accepted <!-- superseded by [[decisions/other]] --> See [[notes/plain]].";
    f.wiki
        .write_page(request(ws, proj, path, body))
        .await
        .unwrap();
    let id = latest_id(&conn, ws, proj, path);
    conn.execute(
        "INSERT OR IGNORE INTO links (from_page_id, to_path, link_type) \
         VALUES (?1, 'decisions/other.md', 'references')",
        params![id],
    )
    .unwrap();
    assert_eq!(
        targets_of(&conn, &id),
        ["decisions/other.md", "notes/plain.md"]
    );
    conn.execute(
        "INSERT INTO backfill_watermarks (name, max_rowid) \
         VALUES ('link_index_scanner_version', 5)",
        [],
    )
    .unwrap();

    let summary = f.wiki.repair_link_index(|| false).await.unwrap();
    assert!(summary.recorded, "{summary:?}");
    assert_eq!(targets_of(&conn, &id), ["notes/plain.md"]);
    assert_eq!(latest_id(&conn, ws, proj, path), id);
}

async fn repair_missing_link(version: i64, body: &str, missing: &str) {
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
        .get_or_create_project(ws, "alpha", None)
        .await
        .unwrap();
    wiki.write_page(request(ws, proj, "index.md", body))
        .await
        .unwrap();

    let conn = open(&store);
    let id = latest_id(&conn, ws, proj, "index.md");
    assert_eq!(targets_of(&conn, &id), [missing, "notes/plain.md"]);
    // Leave the rows the older scanner stored, and its recorded version.
    conn.execute(
        "DELETE FROM links WHERE from_page_id = ?1 AND to_path = ?2",
        params![id, missing],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO backfill_watermarks (name, max_rowid) \
         VALUES ('link_index_scanner_version', ?1) \
         ON CONFLICT (name) DO UPDATE SET max_rowid = excluded.max_rowid",
        [version],
    )
    .unwrap();

    let summary = wiki.repair_link_index(|| false).await.unwrap();

    assert!(!summary.already_current, "{summary:?}");
    assert!(summary.recorded, "{summary:?}");
    assert_eq!(summary.changed, 1, "{summary:?}");
    assert_eq!(targets_of(&conn, &id), [missing, "notes/plain.md"]);
    assert_eq!(recorded_version(&conn), Some(LINK_SCANNER_VERSION));
    assert!(LINK_SCANNER_VERSION > version);
}

/// The manual path: reindexing a page whose file is unchanged writes no new
/// version but brings its stored links up to the current scanner.
#[tokio::test]
async fn reindexing_an_unchanged_page_refreshes_its_link_rows() {
    let f = upgraded_store().await;
    let conn = open(&f.store);
    let (ws, proj, path) = f.code_pages[0];
    let before = latest_id(&conn, ws, proj, path);
    assert_eq!(targets_of(&conn, &before).len(), 5, "fixture");

    let id = f
        .wiki
        .reindex_page(ws, proj, PagePath::new(path).unwrap())
        .await
        .unwrap();

    assert_eq!(&id.as_bytes()[..], &before[..], "no new version");
    assert_eq!(
        targets_of(&conn, &before),
        ["notes/plain.md", "notes/target.md"]
    );
    let (ws2, proj2, path2) = f.code_pages[1];
    assert_eq!(
        targets_of(&conn, &latest_id(&conn, ws2, proj2, path2)).len(),
        5,
        "only the reindexed page changed"
    );
}

/// Security boundary 1p: the repair re-derives a bare Markdown link with page
/// existence answered by the source page's own project. Another project
/// holding the page beside the source must not change how the source's link
/// resolves; that project's own identical page is the control.
#[tokio::test]
async fn repair_resolves_bare_links_against_the_source_project_only() {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let home = store
        .writer
        .get_or_create_project(ws, "home", None)
        .await
        .unwrap();
    let other = store
        .writer
        .get_or_create_project(ws, "other", None)
        .await
        .unwrap();
    let body = "Read [the sibling](b.md).\n\n    [[notes/in-code]]\n";
    wiki.write_page(request(ws, other, "notes/b.md", "Beside.\n"))
        .await
        .unwrap();
    for proj in [home, other] {
        wiki.write_page(request(ws, proj, "notes/a.md", body))
            .await
            .unwrap();
    }
    let conn = open(&store);
    let home_a = latest_id(&conn, ws, home, "notes/a.md");
    let other_a = latest_id(&conn, ws, other, "notes/a.md");
    for id in [&home_a, &other_a] {
        conn.execute(
            "INSERT INTO links (from_page_id, to_page_id, to_workspace, to_project, to_path, link_type) \
             VALUES (?1, NULL, NULL, NULL, 'notes/in-code.md', 'references')",
            params![id],
        )
        .unwrap();
    }
    conn.execute(
        "DELETE FROM backfill_watermarks WHERE name = 'link_index_scanner_version'",
        [],
    )
    .unwrap();

    let summary = wiki.repair_link_index(|| false).await.unwrap();

    assert_eq!(
        (summary.changed, summary.rows_removed),
        (2, 2),
        "{summary:?}"
    );
    assert_eq!(
        targets_of(&conn, &home_a),
        ["b.md"],
        "home has no notes/b.md, so its link reads the root page"
    );
    assert_eq!(
        targets_of(&conn, &other_a),
        ["notes/b.md"],
        "control: the project that holds notes/b.md resolves beside the source"
    );
}
