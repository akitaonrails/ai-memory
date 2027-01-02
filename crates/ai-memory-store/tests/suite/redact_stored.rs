//! `redact_stored_batch` re-applies the current sanitizer to stored text
//! (#3279). The value under test was captured *before* the rule that matches
//! it existed: it goes in through the built-in sanitizer, which does not know
//! it, and is then redacted by a sanitizer carrying a new `extra_patterns`
//! rule — the exact upgrade an operator makes after a leak.
//!
//! Each test states what must change and what must not: a preview writes
//! nothing, an apply leaves no searchable copy, a rerun is a no-op, another
//! project is never touched, and a run cut short finishes on the next one.

use ai_memory_core::{NewPage, PagePath, ProjectId, SanitizeConfig, Sanitizer, Tier, WorkspaceId};
use ai_memory_store::{Compaction, PurgeMode, RedactBatch, RedactBatchOutcome, RedactTable, Store};
use rusqlite::params;

use super::{observe, scope, session};

/// Shaped like nothing the built-in rules know, so capture keeps it.
const CANARY: &str = "CANARY-legacy-0123456789";

fn new_rule() -> Sanitizer {
    Sanitizer::new(&SanitizeConfig {
        extra_patterns: vec!["CANARY-[a-z]+-[0-9]+".into()],
        allowlist: Vec::new(),
    })
    .unwrap()
}

fn raw(store: &Store) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    conn
}

fn uuid() -> Vec<u8> {
    uuid::Uuid::now_v7().as_bytes().to_vec()
}

async fn put_page(store: &Store, ws: WorkspaceId, proj: ProjectId, path: &str, body: &str) {
    store
        .writer
        .upsert_page(NewPage {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new(path).unwrap(),
            title: "notes".into(),
            body: body.into(),
            tier: Tier::Semantic,
            frontmatter_json: serde_json::json!({ "source": format!("pasted {CANARY}") }),
            pinned: false,
            links: Vec::new(),
            author_id: None,
            expires_at: None,
            entities: Vec::new(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
}

/// Plant the canary in every covered store of `(ws, proj)`. `peer` receives
/// one message from this project, so the outbox side of the scope is
/// exercised. Returns nothing: callers read back through SQL.
async fn plant(store: &Store, ws: WorkspaceId, proj: ProjectId, peer: (WorkspaceId, ProjectId)) {
    let sid = session(store, ws, proj).await;
    observe(store, ws, proj, sid, &format!("export DB={CANARY} now")).await;
    observe(store, ws, proj, sid, "nothing secret here").await;
    // Two versions: the first becomes history, the second stays live.
    put_page(
        store,
        ws,
        proj,
        "notes/deploy.md",
        &format!("v1 uses {CANARY}"),
    )
    .await;
    put_page(
        store,
        ws,
        proj,
        "notes/deploy.md",
        &format!("v2 still {CANARY}"),
    )
    .await;

    let conn = raw(store);
    let now = 1_700_000_000_000_000_i64;
    conn.execute(
        "INSERT INTO handoffs (id, workspace_id, project_id, from_agent, summary, \
           open_questions, next_steps, files_touched, created_at) \
         VALUES (?1, ?2, ?3, 'claude-code', ?4, ?5, '[]', '[]', ?6)",
        params![
            uuid(),
            ws.as_bytes(),
            proj.as_bytes(),
            format!("rotated {CANARY}"),
            serde_json::json!([format!("is {CANARY} still valid?")]).to_string(),
            now
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO agent_messages (id, from_workspace_id, from_project_id, from_agent, \
           to_workspace_id, to_project_id, subject, body, created_at) \
         VALUES (?1, ?2, ?3, 'claude-code', ?4, ?5, 'creds', ?6, ?7)",
        params![
            uuid(),
            ws.as_bytes(),
            proj.as_bytes(),
            peer.0.as_bytes(),
            peer.1.as_bytes(),
            format!("use {CANARY}"),
            now
        ],
    )
    .unwrap();
    let wsid = uuid();
    conn.execute(
        "INSERT INTO workstreams (id, workspace_id, project_id, repo_fingerprint, \
           worktree_fingerprint, name, cwd, created_at, selected_at, updated_at) \
         VALUES (?1, ?2, ?3, 'r', 'w', ?4, '/repo', ?5, ?5, ?5)",
        params![
            wsid,
            ws.as_bytes(),
            proj.as_bytes(),
            format!("ws-{}", uuid::Uuid::now_v7()),
            now
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO workstream_events (workstream_id, sequence, event_id, agent_kind, \
           native_session_id, kind, role, content, metadata_json, created_at) \
         VALUES (?1, 1, 'e1', 'codex', 'n1', 'message', 'user', ?2, ?3, ?4)",
        params![
            wsid,
            format!("my key is {CANARY}"),
            serde_json::json!({ "argv": format!("--token {CANARY}") }).to_string(),
            now
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO retrieval_history (id, workspace_id, project_id, session_id, created_at, \
           query, scope_kind, source, duration_us, result_count) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'project', 'fts', 1, 0)",
        params![
            uuid(),
            ws.as_bytes(),
            proj.as_bytes(),
            sid.as_bytes(),
            now,
            format!("where is {CANARY}")
        ],
    )
    .unwrap();
}

/// Run one table's walk to the end, through the writer when `apply`.
async fn walk(
    store: &Store,
    table: RedactTable,
    scope: Option<(WorkspaceId, ProjectId)>,
    apply: bool,
    limit: u32,
) -> RedactBatchOutcome {
    let mut total = RedactBatchOutcome::default();
    let mut after = None;
    loop {
        let batch = RedactBatch {
            table,
            scope,
            after,
            limit,
        };
        let out = if apply {
            ai_memory_store::redact_stored_apply_batch(
                &store.reader,
                &store.writer,
                batch,
                new_rule(),
            )
            .await
            .unwrap()
        } else {
            store
                .reader
                .redact_stored_preview(batch, new_rule())
                .await
                .unwrap()
        };
        total.rows_scanned += out.rows_scanned;
        total.rows_redacted += out.rows_redacted;
        for (k, v) in out.kinds {
            *total.kinds.entry(k).or_insert(0) += v;
        }
        total.hits.extend(out.hits);
        match out.next_after {
            Some(next) => after = Some(next),
            None => return total,
        }
    }
}

const IN_PLACE: [RedactTable; 6] = [
    RedactTable::Observations,
    RedactTable::Handoffs,
    RedactTable::AgentMessages,
    RedactTable::WorkstreamEvents,
    RedactTable::RetrievalHistory,
    RedactTable::PageHistory,
];

async fn apply_all(store: &Store, scope: Option<(WorkspaceId, ProjectId)>) -> u64 {
    let mut rows = 0;
    for table in IN_PLACE {
        rows += walk(store, table, scope, true, 2).await.rows_redacted;
    }
    rows
}

/// Rows in every covered column that still carry the canary, per table, for
/// one project (`None` = all).
fn canary_rows(store: &Store, proj: Option<ProjectId>) -> Vec<(&'static str, i64)> {
    let conn = raw(store);
    let like = format!("%{CANARY}%");
    let p = proj.map(|p| p.as_bytes().to_vec());
    let q = |sql: &str| -> i64 { conn.query_row(sql, params![like, p], |r| r.get(0)).unwrap() };
    vec![
        (
            "observations",
            q(
                "SELECT count(*) FROM observations WHERE (title LIKE ?1 OR body LIKE ?1) \
               AND (?2 IS NULL OR project_id = ?2)",
            ),
        ),
        (
            "handoffs",
            q(
                "SELECT count(*) FROM handoffs WHERE (summary LIKE ?1 OR open_questions LIKE ?1) \
               AND (?2 IS NULL OR project_id = ?2)",
            ),
        ),
        (
            "agent_messages",
            q("SELECT count(*) FROM agent_messages WHERE body LIKE ?1 \
               AND (?2 IS NULL OR from_project_id = ?2)"),
        ),
        (
            "workstream_events",
            q(
                "SELECT count(*) FROM workstream_events e JOIN workstreams w ON w.id = e.workstream_id \
               WHERE (e.content LIKE ?1 OR e.metadata_json LIKE ?1) \
               AND (?2 IS NULL OR w.project_id = ?2)",
            ),
        ),
        (
            "retrieval_history",
            q(
                "SELECT count(*) FROM retrieval_history WHERE query LIKE ?1 \
               AND (?2 IS NULL OR project_id = ?2)",
            ),
        ),
        (
            "page_history",
            q("SELECT count(*) FROM pages WHERE is_latest = 0 \
               AND (body LIKE ?1 OR frontmatter_json LIKE ?1) \
               AND (?2 IS NULL OR project_id = ?2)"),
        ),
    ]
}

fn fts_hits(store: &Store) -> (i64, i64, i64) {
    let conn = raw(store);
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    (
        count("SELECT count(*) FROM observations_fts WHERE observations_fts MATCH 'canary'"),
        count(
            "SELECT count(*) FROM workstream_events_fts WHERE workstream_events_fts MATCH 'canary'",
        ),
        count(
            "SELECT count(*) FROM pages_fts f JOIN pages p ON p.rowid = f.rowid \
             WHERE pages_fts MATCH 'canary' AND p.is_latest = 0",
        ),
    )
}

async fn two_projects(store: &Store) -> ((WorkspaceId, ProjectId), (WorkspaceId, ProjectId)) {
    let a = scope(store, "default", "alpha").await;
    let b = scope(store, "default", "beta").await;
    plant(store, a.0, a.1, b).await;
    plant(store, b.0, b.1, b).await;
    (a, b)
}

#[tokio::test]
async fn a_preview_reports_every_store_and_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (a, _b) = two_projects(&store).await;
    let before = canary_rows(&store, None);

    let mut redacted = Vec::new();
    for table in IN_PLACE {
        let out = walk(&store, table, Some(a), false, 2).await;
        redacted.push((table.as_str(), out.rows_redacted));
        assert!(
            out.hits
                .iter()
                .all(|h| h.project_id == Some(a.1) || table == RedactTable::AgentMessages),
            "{table:?}: a hit outside the scope"
        );
    }
    assert_eq!(
        redacted,
        vec![
            ("observations", 1),
            ("handoffs", 1),
            ("agent_messages", 1),
            ("workstream_events", 1),
            ("retrieval_history", 1),
            ("page_history", 1),
        ],
        "one planted row per store; the clean observation is not counted"
    );
    let live = walk(&store, RedactTable::LivePages, Some(a), false, 2).await;
    assert_eq!(live.rows_redacted, 1);
    assert_eq!(live.hits[0].record, "notes/deploy.md");
    assert!(
        live.hits[0].page_id.is_some(),
        "the caller needs the version to rewrite"
    );

    assert_eq!(
        canary_rows(&store, None),
        before,
        "a preview must not write"
    );
    assert_ne!(
        fts_hits(&store),
        (0, 0, 0),
        "control: the canary is searchable"
    );
}

#[tokio::test]
async fn apply_redacts_every_store_and_search_no_longer_finds_the_value() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = scope(&store, "default", "alpha").await;
    plant(&store, ws.0, ws.1, ws).await;
    // A vector computed from the unredacted history version.
    let conn = raw(&store);
    let history_id: Vec<u8> = conn
        .query_row(
            "SELECT id FROM pages WHERE is_latest = 0 AND path = 'notes/deploy.md'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    conn.execute(
        "INSERT INTO page_embeddings (page_id, vector, provider, model, dim, created_at) \
         VALUES (?1, x'00000000', 'p', 'm', 1, 0)",
        params![history_id],
    )
    .unwrap();

    let rows = apply_all(&store, None).await;
    assert_eq!(rows, 6);
    assert!(
        canary_rows(&store, None).iter().all(|(_, n)| *n == 0),
        "{:?}",
        canary_rows(&store, None)
    );
    assert_eq!(fts_hits(&store), (0, 0, 0), "an FTS index still matches");
    // The CJK indexes were rebuilt for the rewritten rows in the same
    // transaction, not left for a later backfill.
    let missing_cjk: i64 = conn
        .query_row(
            "SELECT (SELECT count(*) FROM observations o WHERE NOT EXISTS \
               (SELECT 1 FROM observations_cjk_fts f WHERE f.rowid = o.rowid)) \
             + (SELECT count(*) FROM pages p WHERE NOT EXISTS \
               (SELECT 1 FROM pages_cjk_fts f WHERE f.rowid = p.rowid))",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(missing_cjk, 0);

    let (body, sha, embeddings): (String, Vec<u8>, i64) = conn
        .query_row(
            "SELECT body, body_sha256, \
               (SELECT count(*) FROM page_embeddings WHERE page_id = pages.id) \
             FROM pages WHERE id = ?1",
            params![history_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(body, "v1 uses [REDACTED:custom]");
    use sha2::Digest;
    assert_eq!(sha, sha2::Sha256::digest(body.as_bytes()).to_vec());
    assert_eq!(embeddings, 0, "the stale vector must go");
    let json: String = conn
        .query_row("SELECT metadata_json FROM workstream_events", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(
        serde_json::from_str::<serde_json::Value>(&json).is_ok(),
        "a JSON column stays JSON: {json}"
    );
    // The live page is the wiki's to rewrite; the store left it alone.
    let live: String = conn
        .query_row(
            "SELECT body FROM pages WHERE is_latest = 1 AND path = 'notes/deploy.md'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(live.contains(CANARY));
    // The clean observation was not rewritten.
    let clean: i64 = conn
        .query_row(
            "SELECT count(*) FROM observations WHERE body = 'nothing secret here'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(clean, 1);
}

#[tokio::test]
async fn a_second_run_finds_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = scope(&store, "default", "alpha").await;
    plant(&store, ws.0, ws.1, ws).await;
    assert_eq!(apply_all(&store, None).await, 6);
    assert_eq!(apply_all(&store, None).await, 0, "a rerun must be a no-op");
    for table in IN_PLACE {
        assert_eq!(walk(&store, table, None, false, 50).await.rows_redacted, 0);
    }
}

/// Redacting project alpha leaves project beta's copies exactly as they
/// were. Alpha's message to beta is alpha's outbox, so it is in alpha's
/// scope; beta's message to itself is not.
#[tokio::test]
async fn a_scoped_run_never_touches_another_project() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (a, b) = two_projects(&store).await;
    let beta_before = canary_rows(&store, Some(b.1));
    assert!(beta_before.iter().all(|(_, n)| *n > 0), "{beta_before:?}");

    assert_eq!(apply_all(&store, Some(a)).await, 6);

    assert!(
        canary_rows(&store, Some(a.1)).iter().all(|(_, n)| *n == 0),
        "{:?}",
        canary_rows(&store, Some(a.1))
    );
    assert_eq!(canary_rows(&store, Some(b.1)), beta_before);
}

/// A run stopped after its first batch leaves that batch redacted and the
/// rest as it was; the next run finishes the job and ends in the same state
/// as an uninterrupted run.
#[tokio::test]
async fn a_run_cut_short_is_finished_by_the_next_one() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = scope(&store, "default", "alpha").await;
    plant(&store, ws.0, ws.1, ws).await;
    let sid = session(&store, ws.0, ws.1).await;
    observe(&store, ws.0, ws.1, sid, &format!("second {CANARY}")).await;

    let first = ai_memory_store::redact_stored_apply_batch(
        &store.reader,
        &store.writer,
        RedactBatch {
            table: RedactTable::Observations,
            scope: None,
            after: None,
            limit: 1,
        },
        new_rule(),
    )
    .await
    .unwrap();
    assert_eq!(first.rows_redacted, 1);
    assert!(first.next_after.is_some(), "the walk was not finished");
    // The "crash": the walk is abandoned here.
    assert_eq!(canary_rows(&store, None)[0], ("observations", 1));

    assert_eq!(
        apply_all(&store, None).await,
        6,
        "the rest, and only the rest"
    );
    assert!(canary_rows(&store, None).iter().all(|(_, n)| *n == 0));
    assert_eq!(fts_hits(&store), (0, 0, 0));
}

/// A prose page that merely wears the ledger filename is a live page the
/// wiki must rewrite, not a detached ledger row the store may edit in place.
#[tokio::test]
async fn only_a_real_ledger_live_row_is_redacted_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store, "default", "alpha").await;
    put_page(
        &store,
        ws,
        proj,
        "log-2026-09.md",
        &format!("## [2026-09-05T00:00:00Z] tool Bash: echo {CANARY}\n"),
    )
    .await;
    put_page(
        &store,
        ws,
        proj,
        "log-2026-10.md",
        &format!("# October\n\nprose {CANARY}\n"),
    )
    .await;

    let history = walk(&store, RedactTable::PageHistory, None, true, 10).await;
    assert_eq!(history.hits.len(), 1);
    assert_eq!(history.hits[0].record, "log-2026-09.md");
    let live = walk(&store, RedactTable::LivePages, None, false, 10).await;
    assert_eq!(live.hits.len(), 1);
    assert_eq!(live.hits[0].record, "log-2026-10.md");
}

/// A version whose only match is in its frontmatter keeps its title and body,
/// so the CJK triggers leave its derived row alone; re-inserting one anyway
/// failed the batch on the row's primary key.
#[tokio::test]
async fn a_frontmatter_only_redaction_keeps_the_cjk_row_and_commits() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store, "default", "alpha").await;
    put_page(&store, ws, proj, "notes/meta.md", "clean v1").await;
    put_page(&store, ws, proj, "notes/meta.md", "clean v2").await;

    let out = walk(&store, RedactTable::PageHistory, None, true, 10).await;
    assert_eq!(out.rows_redacted, 1);
    let (fm, cjk): (String, i64) = raw(&store)
        .query_row(
            "SELECT frontmatter_json, \
               (SELECT count(*) FROM pages_cjk_fts f WHERE f.rowid = pages.rowid) \
             FROM pages WHERE is_latest = 0",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(
        !fm.contains(CANARY) && fm.contains("[REDACTED:custom]"),
        "{fm}"
    );
    assert_eq!(cjk, 1);
}

/// Megabytes of text, so the slow tier.
mod slow {
    use super::*;

    /// A row count alone does not bound a batch: one superseded ledger
    /// version can be hundreds of megabytes. A batch stops at its text
    /// budget (but always takes one row) and the walk still reaches every
    /// row after it.
    #[tokio::test]
    async fn a_batch_stops_at_its_text_budget_and_the_walk_still_finishes() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, proj) = scope(&store, "default", "alpha").await;
        let big = "x".repeat(33 * 1024 * 1024);
        put_page(&store, ws, proj, "notes/big.md", &big).await;
        put_page(&store, ws, proj, "notes/big.md", "now small").await;
        put_page(&store, ws, proj, "notes/deploy.md", &format!("v1 {CANARY}")).await;
        put_page(&store, ws, proj, "notes/deploy.md", "v2 clean").await;

        let first = store
            .reader
            .redact_stored_preview(
                RedactBatch {
                    table: RedactTable::PageHistory,
                    scope: None,
                    after: None,
                    limit: 256,
                },
                new_rule(),
            )
            .await
            .unwrap();
        assert_eq!(
            first.rows_scanned, 1,
            "the oversized version fills a batch alone"
        );
        assert!(first.next_after.is_some(), "and the walk goes on");

        let all = walk(&store, RedactTable::PageHistory, None, true, 256).await;
        // Both history versions carry the canary in their frontmatter: the
        // big one, and the one after it that the walk must still reach.
        assert_eq!(
            all.rows_redacted, 2,
            "the canary after the big row is reached"
        );
    }
}

/// The stores beyond raw history, one canary each, in project `(ws, proj)`.
/// Two rows have no project at all: an audit entry and a bootstrap resume
/// row.
async fn plant_more(store: &Store, ws: WorkspaceId, proj: ProjectId) {
    let sid = session(store, ws, proj).await;
    observe(store, ws, proj, sid, "a clean prompt").await;
    put_page(store, ws, proj, "notes/other.md", "clean body").await;
    let conn = raw(store);
    let (w, p, s) = (
        ws.as_bytes().to_vec(),
        proj.as_bytes().to_vec(),
        sid.as_bytes().to_vec(),
    );
    let c = |what: &str| format!("{what} {CANARY}");
    let j = |what: &str| serde_json::json!({ what: c(what) }).to_string();
    let page_id: Vec<u8> = conn
        .query_row(
            "SELECT id FROM pages WHERE path = 'notes/other.md' AND project_id = ?1",
            params![p],
            |r| r.get(0),
        )
        .unwrap();
    let exec = |sql: &str, args: &[&dyn rusqlite::ToSql]| {
        conn.execute(sql, args)
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    };
    exec(
        "UPDATE observations SET extension = ?1, file_path = ?2 \
         WHERE session_id = ?3 AND body = 'a clean prompt'",
        &[&j("ext"), &c("/tmp/x"), &s],
    );
    exec(
        "UPDATE sessions SET display_name = ?1, cwd = ?2 WHERE id = ?3",
        &[&c("name"), &c("/home/me"), &s],
    );
    exec(
        "INSERT INTO handoffs (id, workspace_id, project_id, from_agent, summary, cwd, created_at) \
         VALUES (?1, ?2, ?3, 'codex', 'clean', ?4, 1)",
        &[&uuid(), &w, &p, &c("/home/me")],
    );
    exec(
        "INSERT INTO workstreams (id, workspace_id, project_id, repo_fingerprint, \
           worktree_fingerprint, name, cwd, created_at, selected_at, updated_at) \
         VALUES (?1, ?2, ?3, 'r', 'w', ?4, ?5, 1, 1, 1)",
        &[
            &uuid(),
            &w,
            &p,
            &format!("n-{}", uuid::Uuid::now_v7()),
            &c("/w"),
        ],
    );
    let history = uuid();
    exec(
        "INSERT INTO retrieval_history (id, workspace_id, project_id, session_id, created_at, \
           query, scope_kind, source, duration_us, result_count) \
         VALUES (?1, ?2, ?3, ?4, 1, 'clean', 'project', 'fts', 1, 1)",
        &[&history, &w, &p, &s],
    );
    exec(
        "INSERT INTO retrieval_history_hits (history_id, position, page_path, explanation) \
         VALUES (?1, 0, 'notes/other.md', ?2)",
        &[&history, &j("why")],
    );
    exec(
        "INSERT INTO query_page_signals (workspace_id, project_id, query_hash, page_id, \
           query_text, last_seen) VALUES (?1, ?2, x'01', ?3, ?4, 1)",
        &[&w, &p, &page_id, &c("query")],
    );
    exec(
        "INSERT INTO audit_log (at, op, workspace_id, project_id, detail) \
         VALUES (1, 'write', ?1, ?2, ?3)",
        &[&w, &p, &j("detail")],
    );
    exec(
        "INSERT INTO audit_log (at, op, detail) VALUES (1, 'global', ?1)",
        &[&j("global")],
    );
    exec(
        "INSERT INTO profile_candidates (workspace_id, project_id, source_kind, source_ref, \
           topic_key, category, statement, quote, observed_at, generality) \
         VALUES (?1, ?2, 'prompt', ?3, 'k', 'tooling', ?4, 'clean', 1, 'project')",
        &[
            &w,
            &p,
            &format!("r-{}", uuid::Uuid::now_v7()),
            &c("statement"),
        ],
    );
    let run = uuid();
    exec(
        "INSERT INTO auto_improve_runs (id, workspace_id, project_id, summary, \
           config_json, proposal_actor_json, created_at) VALUES (?1, ?2, ?3, ?4, ?5, '{}', 1)",
        &[
            &run,
            &w,
            &p,
            &c("summary"),
            // An eval command's output, kept with the run's settings (#3305).
            &serde_json::json!({ "eval_results": [{ "reason": c("eval reason") }] }).to_string(),
        ],
    );
    let proposal = uuid();
    exec(
        "INSERT INTO auto_improve_proposals (id, run_id, workspace_id, project_id, status, \
           operation, target_path, kind, title, confidence, rationale, body_markdown, \
           body_sha256, artifact_path, staged_at) \
         VALUES (?1, ?2, ?3, ?4, 'pending', 'create', ?5, 'gotcha', 'clean', 0.5, 'clean', \
           ?6, x'00', 'a.md', 1)",
        &[
            &proposal,
            &run,
            &w,
            &p,
            &format!("gotchas/{}.md", uuid::Uuid::now_v7()),
            &c("body"),
        ],
    );
    exec(
        "INSERT INTO auto_improve_proposal_events (proposal_id, event, actor_json, \
           detail_json, at) VALUES (?1, 'staged', '{}', ?2, 1)",
        &[&proposal, &j("detail")],
    );
    exec(
        "INSERT INTO auto_improve_rejections (id, workspace_id, project_id, reason, \
           normalized_fingerprint, summary, created_at) VALUES (?1, ?2, ?3, ?4, 'f', 'clean', 1)",
        &[&uuid(), &w, &p, &c("reason")],
    );
    exec(
        "INSERT INTO auto_improve_scheduler_claims (workspace_id, project_id, session_id, \
           claimed_at, last_error) VALUES (?1, ?2, ?3, 1, ?4)",
        &[&w, &p, &s, &c("error")],
    );
    exec(
        "INSERT INTO session_consolidation_jobs (session_id, workspace_id, project_id, \
           generation, state, requested_at, next_attempt_at, last_error) \
         VALUES (?1, ?2, ?3, 1, 'failed', 1, 1, ?4)",
        &[&s, &w, &p, &c("error")],
    );
    exec(
        "INSERT INTO consolidation_chunk_progress (workspace_id, project_id, session_id, \
           chunk_fingerprint, extraction_json, created_at) VALUES (?1, ?2, ?3, 'f', ?4, 1)",
        &[&w, &p, &s, &j("facts")],
    );
    exec(
        "INSERT INTO bootstrap_chunk_progress (fingerprint, chunk_index, pages_json, \
           rationale, created_at) VALUES (?1, 0, '[]', ?2, 1)",
        &[&format!("fp-{}", uuid::Uuid::now_v7()), &c("rationale")],
    );
    exec(
        "INSERT INTO page_feedback (id, page_id, workspace_id, project_id, kind, reason, \
           salience_after, created_at) VALUES (?1, ?2, ?3, ?4, 'wrong', ?5, 1.0, 1)",
        &[&uuid(), &page_id, &w, &p, &c("reason")],
    );
    exec(
        "INSERT INTO page_embed_failures (page_id, at, outcome, detail) \
         VALUES (?1, 1, 'failed', ?2)",
        &[&page_id, &c("provider said")],
    );
    exec(
        "INSERT INTO entities (id, workspace_id, project_id, name, created_at) \
         VALUES (?1, ?2, ?3, ?4, 1)",
        &[&uuid(), &w, &p, &CANARY],
    );
    exec(
        "INSERT INTO entities (id, workspace_id, project_id, name, created_at) \
         VALUES (?1, ?2, ?3, 'postgres', 1)",
        &[&uuid(), &w, &p],
    );
}

/// The newer stores, by table: rows still holding the canary in a walked
/// column, for one project or for rows with no project (`None`).
fn canary_rows_more(store: &Store, proj: Option<ProjectId>) -> Vec<(&'static str, i64)> {
    let conn = raw(store);
    let like = format!("%{CANARY}%");
    let p = proj.map(|p| p.as_bytes().to_vec());
    let q = |table: &'static str, sql: &str| -> (&'static str, i64) {
        let n = conn
            .query_row(sql, params![like, p], |r| r.get(0))
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        (table, n)
    };
    vec![
        q(
            "observations",
            "SELECT count(*) FROM observations WHERE (extension LIKE ?1 OR file_path LIKE ?1) AND project_id IS ?2",
        ),
        q(
            "sessions",
            "SELECT count(*) FROM sessions WHERE (display_name LIKE ?1 OR cwd LIKE ?1) AND project_id IS ?2",
        ),
        q(
            "handoffs",
            "SELECT count(*) FROM handoffs WHERE cwd LIKE ?1 AND project_id IS ?2",
        ),
        q(
            "workstreams",
            "SELECT count(*) FROM workstreams WHERE cwd LIKE ?1 AND project_id IS ?2",
        ),
        q(
            "retrieval_history_hits",
            "SELECT count(*) FROM retrieval_history_hits t JOIN retrieval_history h ON h.id = t.history_id WHERE t.explanation LIKE ?1 AND h.project_id IS ?2",
        ),
        q(
            "query_page_signals",
            "SELECT count(*) FROM query_page_signals WHERE query_text LIKE ?1 AND project_id IS ?2",
        ),
        q(
            "audit_log",
            "SELECT count(*) FROM audit_log WHERE detail LIKE ?1 AND project_id IS ?2",
        ),
        q(
            "profile_candidates",
            "SELECT count(*) FROM profile_candidates WHERE statement LIKE ?1 AND project_id IS ?2",
        ),
        q(
            "auto_improve_runs",
            "SELECT count(*) FROM auto_improve_runs \
             WHERE (summary LIKE ?1 OR config_json LIKE ?1) AND project_id IS ?2",
        ),
        q(
            "auto_improve_proposals",
            "SELECT count(*) FROM auto_improve_proposals WHERE body_markdown LIKE ?1 AND project_id IS ?2",
        ),
        q(
            "auto_improve_proposal_events",
            "SELECT count(*) FROM auto_improve_proposal_events e JOIN auto_improve_proposals p ON p.id = e.proposal_id WHERE e.detail_json LIKE ?1 AND p.project_id IS ?2",
        ),
        q(
            "auto_improve_rejections",
            "SELECT count(*) FROM auto_improve_rejections WHERE reason LIKE ?1 AND project_id IS ?2",
        ),
        q(
            "auto_improve_scheduler_claims",
            "SELECT count(*) FROM auto_improve_scheduler_claims WHERE last_error LIKE ?1 AND project_id IS ?2",
        ),
        q(
            "session_consolidation_jobs",
            "SELECT count(*) FROM session_consolidation_jobs WHERE last_error LIKE ?1 AND project_id IS ?2",
        ),
        q(
            "consolidation_chunk_progress",
            "SELECT count(*) FROM consolidation_chunk_progress WHERE extraction_json LIKE ?1 AND project_id IS ?2",
        ),
        q(
            "bootstrap_chunk_progress",
            "SELECT count(*) FROM bootstrap_chunk_progress WHERE rationale LIKE ?1 AND ?2 IS NULL",
        ),
        q(
            "page_feedback",
            "SELECT count(*) FROM page_feedback WHERE reason LIKE ?1 AND project_id IS ?2",
        ),
        q(
            "page_embed_failures",
            "SELECT count(*) FROM page_embed_failures f JOIN pages p ON p.id = f.page_id WHERE f.detail LIKE ?1 AND p.project_id IS ?2",
        ),
        q(
            "entities",
            "SELECT count(*) FROM entities WHERE name LIKE ?1 AND project_id IS ?2",
        ),
    ]
}

const MORE: [RedactTable; 18] = [
    RedactTable::Observations,
    RedactTable::Sessions,
    RedactTable::Handoffs,
    RedactTable::Workstreams,
    RedactTable::RetrievalHistoryHits,
    RedactTable::QueryPageSignals,
    RedactTable::AuditLog,
    RedactTable::ProfileCandidates,
    RedactTable::AutoImproveRuns,
    RedactTable::AutoImproveProposals,
    RedactTable::AutoImproveProposalEvents,
    RedactTable::AutoImproveRejections,
    RedactTable::AutoImproveSchedulerClaims,
    RedactTable::SessionConsolidationJobs,
    RedactTable::ConsolidationChunkProgress,
    RedactTable::BootstrapChunkProgress,
    RedactTable::PageFeedback,
    RedactTable::PageEmbedFailures,
];

/// Every store beyond raw history is reached, a scoped run leaves another
/// project and the project-less rows alone, and only a run over every
/// project reaches the rows that have none.
#[tokio::test]
async fn every_other_store_is_redacted_and_rows_without_a_project_need_a_global_run() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = scope(&store, "default", "alpha").await;
    let b = scope(&store, "default", "beta").await;
    plant_more(&store, a.0, a.1).await;
    plant_more(&store, b.0, b.1).await;
    let nowhere = canary_rows_more(&store, None);
    let beta = canary_rows_more(&store, Some(b.1));
    for (table, n) in canary_rows_more(&store, Some(a.1)) {
        if table != "bootstrap_chunk_progress" {
            assert!(n > 0, "control: {table} planted");
        }
    }
    let proposal_sha = |conn: &rusqlite::Connection| -> Vec<u8> {
        conn.query_row(
            "SELECT body_sha256 FROM auto_improve_proposals WHERE project_id = ?1",
            params![a.1.as_bytes()],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(proposal_sha(&raw(&store)), vec![0]);

    // Previewed first: nothing moves.
    for table in MORE.into_iter().chain(RedactTable::AFTER_PAGES) {
        let out = walk(&store, table, Some(a), false, 1).await;
        assert!(
            out.hits.iter().all(|h| h.project_id == Some(a.1)),
            "{table:?}: a hit outside the scope"
        );
        assert!(
            out.hits.iter().all(|h| !h.record.contains("CANARY")),
            "{table:?}: a location carried text"
        );
    }
    assert_eq!(canary_rows_more(&store, Some(b.1)), beta);

    for table in MORE.into_iter().chain(RedactTable::AFTER_PAGES) {
        walk(&store, table, Some(a), true, 1).await;
    }
    let left: Vec<_> = canary_rows_more(&store, Some(a.1))
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .collect();
    assert!(left.is_empty(), "alpha still holds the canary in {left:?}");
    assert_eq!(
        canary_rows_more(&store, Some(b.1)),
        beta,
        "beta was touched"
    );
    assert_eq!(
        canary_rows_more(&store, None),
        nowhere,
        "a scoped run reached rows with no project"
    );
    let conn = raw(&store);
    let body: String = conn
        .query_row(
            "SELECT body_markdown FROM auto_improve_proposals WHERE project_id = ?1",
            params![a.1.as_bytes()],
            |r| r.get(0),
        )
        .unwrap();
    use sha2::Digest;
    assert_eq!(
        proposal_sha(&conn),
        sha2::Sha256::digest(body.as_bytes()).to_vec(),
        "a proposal's body hash follows its body"
    );
    let entities: Vec<String> = conn
        .prepare("SELECT name FROM entities WHERE project_id = ?1")
        .unwrap()
        .query_map(params![a.1.as_bytes()], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        entities,
        vec!["postgres".to_string()],
        "a matching entity is deleted"
    );

    for table in MORE.into_iter().chain(RedactTable::AFTER_PAGES) {
        walk(&store, table, None, true, 1).await;
    }
    for proj in [None, Some(b.1)] {
        let left: Vec<_> = canary_rows_more(&store, proj)
            .into_iter()
            .filter(|(_, n)| *n > 0)
            .collect();
        assert!(left.is_empty(), "{proj:?} still holds {left:?}");
    }
    for table in MORE.into_iter().chain(RedactTable::AFTER_PAGES) {
        assert_eq!(
            walk(&store, table, None, false, 1).await.rows_redacted,
            0,
            "{table:?}: a rerun found more"
        );
    }
}

/// The coverage contract: every text or blob column of the migrated schema
/// is walked or excluded with a reason, and neither list names a column that
/// does not exist. A new migration that adds a column fails here until it
/// says which.
#[test]
fn every_text_column_is_redacted_or_excluded_with_a_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let conn = raw(&store);
    let virtual_tables: Vec<String> = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND sql LIKE 'CREATE VIRTUAL%'",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        virtual_tables.iter().any(|t| t == "pages_fts"),
        "{virtual_tables:?}"
    );
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let covered = ai_memory_store::redact_covered_columns();
    let excluded: std::collections::BTreeMap<(&str, &str), &str> =
        ai_memory_store::REDACT_EXCLUDED_COLUMNS
            .iter()
            .map(|(t, c, r)| ((*t, *c), *r))
            .collect();
    let mut schema = std::collections::BTreeSet::new();
    let mut unaccounted = Vec::new();
    for table in &tables {
        // SQLite's own tables, the migration runner's bookkeeping, and the
        // FTS indexes with their shadow tables: each FTS index is derived
        // from walked columns and follows them through its triggers.
        if table.starts_with("sqlite_")
            || table == "refinery_schema_history"
            || virtual_tables
                .iter()
                .any(|v| table == v || table.starts_with(&format!("{v}_")))
        {
            continue;
        }
        let mut stmt = conn
            .prepare(&format!(
                "SELECT name, upper(type) FROM pragma_table_info('{table}')"
            ))
            .unwrap();
        let columns: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for (column, ty) in columns {
            let textual = ty.is_empty()
                || ty.contains("TEXT")
                || ty.contains("CHAR")
                || ty.contains("CLOB")
                || ty.contains("BLOB");
            if !textual {
                continue;
            }
            let key = (table.clone(), column.clone());
            let walked = covered.iter().any(|(t, c)| *t == table && *c == column);
            let reason = excluded.get(&(table.as_str(), column.as_str()));
            match (walked, reason) {
                (true, None) => {}
                (false, Some(reason)) => assert!(!reason.is_empty()),
                (true, Some(_)) => {
                    unaccounted.push(format!("{table}.{column}: walked AND excluded"))
                }
                (false, None) => unaccounted.push(format!("{table}.{column} ({ty})")),
            }
            schema.insert(key);
        }
    }
    assert!(
        unaccounted.is_empty(),
        "text columns neither redacted nor excluded with a reason \
         (add them to a walk in redact.rs or to REDACT_EXCLUDED_COLUMNS): {unaccounted:#?}"
    );
    let stale: Vec<String> = covered
        .iter()
        .copied()
        .chain(excluded.keys().copied())
        .filter(|(t, c)| !schema.contains(&(t.to_string(), c.to_string())))
        .map(|(t, c)| format!("{t}.{c}"))
        .collect();
    assert!(
        stale.is_empty(),
        "listed columns that do not exist: {stale:?}"
    );
}

/// The writer applies what a reader scanned, each row only if it still holds
/// the scanned text: a row a capture or an edit changed in between is
/// skipped and counted, never overwritten with a scrub of stale text.
#[tokio::test]
async fn a_row_changed_after_the_scan_is_skipped_not_overwritten() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = scope(&store, "default", "alpha").await;
    let sid = session(&store, ws.0, ws.1).await;
    observe(&store, ws.0, ws.1, sid, &format!("first {CANARY}")).await;
    observe(&store, ws.0, ws.1, sid, &format!("second {CANARY}")).await;
    let batch = RedactBatch {
        table: RedactTable::Observations,
        scope: None,
        after: None,
        limit: 256,
    };
    let (outcome, plan) = store
        .reader
        .redact_stored_scan(batch, new_rule())
        .await
        .unwrap();
    assert_eq!(outcome.rows_redacted, 2);
    assert_eq!(plan.len(), 2);

    // Between the scan and the write, one row is edited.
    let edited = format!("edited meanwhile {CANARY}");
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute(
        "UPDATE observations SET body = ?1 WHERE body LIKE 'second%'",
        params![edited],
    )
    .unwrap();

    let skipped = store.writer.redact_stored_apply(plan).await.unwrap();
    assert_eq!(skipped, 1);
    let bodies: Vec<String> = conn
        .prepare("SELECT body FROM observations ORDER BY rowid")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(bodies[0].contains("[REDACTED:custom]"), "{bodies:?}");
    assert_eq!(bodies[1], edited, "the newer text was not overwritten");
    // The next pass picks the edited row up.
    assert_eq!(apply_all(&store, None).await, 1);
}

/// Deleted and rewritten bytes stay in the database file until a rebuild,
/// `VACUUM` and WAL checkpoint have all finished. The store remembers that a
/// redaction still owes one, across runs, so a rerun that finds no row left
/// to rewrite cannot be mistaken for a clean database.
#[tokio::test]
async fn a_rewrite_owes_a_reclaim_until_a_compaction() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (a, _) = two_projects(&store).await;
    let owed = || async { store.reader.redact_reclaim_pending().await.unwrap() };

    walk(&store, RedactTable::Observations, None, false, 256).await;
    assert!(
        !owed().await,
        "a preview rewrites nothing, so it owes nothing"
    );

    walk(&store, RedactTable::Observations, Some(a), true, 256).await;
    assert!(owed().await, "a rewrite leaves its old bytes in free pages");
    apply_all(&store, None).await;
    assert_eq!(apply_all(&store, None).await, 0, "control: nothing left");
    assert!(owed().await, "a rerun that finds nothing must not clear it");

    let done = store.writer.compact().await.unwrap();
    assert!(done.wal_truncated);
    assert!(!owed().await);
}

/// A purge deletes text without erasing its bytes, so it owes the same
/// compaction a redaction does. A preview deletes nothing and owes nothing.
#[tokio::test]
async fn every_purge_owes_a_reclaim() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (a, _) = two_projects(&store).await;
    let id = session(&store, a.0, a.1).await;
    for purge in ["session", "project", "workspace"] {
        for mode in [PurgeMode::Preview, PurgeMode::Commit] {
            let writer = &store.writer;
            match purge {
                "session" => {
                    writer
                        .purge_session(a.0, a.1, id, None, Compaction::Skip, mode)
                        .await
                        .unwrap();
                }
                "project" => {
                    writer
                        .purge_project(a.0, a.1, "alpha", None, true, Compaction::Skip, mode)
                        .await
                        .unwrap();
                }
                _ => {
                    writer
                        .delete_workspace(a.0, true, Compaction::Skip, mode)
                        .await
                        .unwrap();
                }
            }
            assert_eq!(
                store.reader.redact_reclaim_pending().await.unwrap(),
                mode == PurgeMode::Commit,
                "{purge} {mode:?}"
            );
        }
        store.writer.compact().await.unwrap();
    }
}

/// A candidate's topic key, and the ledger row of the entry written from it,
/// are the statement's own words in another order: redacting the statement
/// alone would leave the credential's words in both.
#[tokio::test]
async fn a_matching_profile_candidate_goes_with_its_topic_words() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = scope(&store, "default", "alpha").await;
    let profile = scope(&store, "_global", "profile").await;
    let conn = raw(&store);
    let topic = "0123456789 canary legacy login";
    for (source, topic, statement, quote) in [
        ("leaky", topic, format!("Login with {CANARY}"), "clean"),
        ("clean", "pnpm use", "Use pnpm".to_string(), "clean"),
        // Only the quote matches: the topic words are clean, so the entry
        // written from them keeps its ledger row.
        ("quoted", "rust use", "Use Rust".to_string(), CANARY),
    ] {
        conn.execute(
            "INSERT INTO profile_candidates (workspace_id, project_id, source_kind, source_ref, \
               topic_key, category, statement, quote, observed_at, generality) \
             VALUES (?1, ?2, 'prompt', ?3, ?4, 'tooling', ?5, ?6, 1, 'project')",
            params![
                a.0.as_bytes(),
                a.1.as_bytes(),
                source,
                topic,
                statement,
                quote
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO profile_entry_ledger (workspace_id, project_id, path, topic_key, \
               written_at) VALUES (?1, ?2, ?3, ?4, 1)",
            params![
                profile.0.as_bytes(),
                profile.1.as_bytes(),
                format!("profile/{source}.md"),
                topic
            ],
        )
        .unwrap();
    }

    let out = walk(&store, RedactTable::ProfileCandidates, Some(a), true, 256).await;
    assert_eq!(out.rows_redacted, 2);
    let column = |sql: &str| -> Vec<String> {
        conn.prepare(sql)
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        column("SELECT topic_key FROM profile_candidates"),
        ["pnpm use"]
    );
    assert_eq!(
        column("SELECT topic_key FROM profile_entry_ledger ORDER BY topic_key"),
        ["pnpm use", "rust use"]
    );
}

/// A ledger row can belong to a profile another project feeds, where it may
/// record that a user removed the entry. A scoped run keeps it while that
/// project's candidate still has the topic, and the last candidate takes it.
#[tokio::test]
async fn a_ledger_row_stays_while_another_project_has_its_topic() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = scope(&store, "default", "alpha").await;
    let b = scope(&store, "team-b", "beta").await;
    let profile = scope(&store, "team-b", "profile").await;
    let conn = raw(&store);
    for (ws, proj) in [a, b] {
        conn.execute(
            "INSERT INTO profile_candidates (workspace_id, project_id, source_kind, source_ref, \
               topic_key, category, statement, quote, observed_at, generality) \
             VALUES (?1, ?2, 'prompt', 's', 'canary login', 'tooling', ?3, 'q', 1, 'project')",
            params![
                ws.as_bytes(),
                proj.as_bytes(),
                format!("Login with {CANARY}")
            ],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO profile_entry_ledger (workspace_id, project_id, path, topic_key, written_at) \
         VALUES (?1, ?2, 'profile/login.md', 'canary login', 1)",
        params![profile.0.as_bytes(), profile.1.as_bytes()],
    )
    .unwrap();
    let left = || -> i64 {
        conn.query_row("SELECT COUNT(*) FROM profile_entry_ledger", [], |r| {
            r.get(0)
        })
        .unwrap()
    };

    walk(&store, RedactTable::ProfileCandidates, Some(a), true, 256).await;
    assert_eq!(left(), 1, "beta's candidate still has the topic");
    walk(&store, RedactTable::ProfileCandidates, None, true, 256).await;
    assert_eq!(left(), 0);
}

/// Names are lookup keys, so a run never rewrites one, but it says which
/// column holds a credential. A scoped run counts only its own project.
#[tokio::test]
async fn a_name_that_carries_a_credential_is_counted_by_column_and_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = scope(&store, "default", "alpha").await;
    let b = scope(&store, "default", "beta").await;
    let conn = raw(&store);
    for (ws, proj) in [a, b] {
        put_page(&store, ws, proj, "ops/.aws-setup.md", "clean").await;
        session(&store, ws, proj).await;
    }
    let names = |scope| {
        let reader = store.reader.clone();
        async move {
            reader
                .redact_names(scope, new_rule())
                .await
                .unwrap()
                .into_iter()
                .map(|m| (m.table, m.column, m.rows))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(
        names(None).await,
        [],
        "control: ordinary names do not count"
    );

    let leaky = format!("ops/{CANARY}.md");
    put_page(&store, a.0, a.1, &leaky, "v1").await;
    put_page(&store, a.0, a.1, &leaky, "v2").await;
    let stream = uuid();
    conn.execute(
        "INSERT INTO workstreams (id, workspace_id, project_id, repo_fingerprint, \
           worktree_fingerprint, name, cwd, created_at, selected_at, updated_at) \
         VALUES (?1, ?2, ?3, 'r', 'w', ?4, '/r', 1, 1, 1)",
        params![stream, a.0.as_bytes(), a.1.as_bytes(), CANARY],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO workstream_events (workstream_id, sequence, event_id, agent_kind, \
           native_session_id, kind, role, content, metadata_json, created_at) \
         VALUES (?1, 1, 'e1', 'codex', ?2, 'message', 'user', 'clean', '{}', 1)",
        params![stream, format!("run-{CANARY}")],
    )
    .unwrap();
    conn.execute(
        "UPDATE projects SET identity = ?1 WHERE id = ?2",
        params![format!("git-{CANARY}"), a.1.as_bytes()],
    )
    .unwrap();

    let alpha = names(Some(a)).await;
    for want in [
        ("pages", "path", 2),
        ("projects", "identity", 1),
        ("workstreams", "name", 1),
        ("workstream_events", "native_session_id", 1),
    ] {
        assert!(alpha.contains(&want), "{want:?} missing: {alpha:?}");
    }
    assert_eq!(names(Some(b)).await, [], "beta holds none of them");
    assert_eq!(names(None).await, alpha);
    let paths: i64 = conn
        .query_row(
            "SELECT count(*) FROM pages WHERE path = ?1",
            params![leaky],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(paths, 2, "a name is reported, never rewritten");
}

/// A name column whose table cannot be read, or whose scope clause is wrong,
/// fails here on the migrated schema instead of in an operator's run.
#[tokio::test]
async fn every_name_column_can_be_read_with_and_without_a_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = scope(&store, "default", "alpha").await;
    for scope in [None, Some(a)] {
        assert_eq!(
            store.reader.redact_names(scope, new_rule()).await.unwrap(),
            []
        );
    }
}

/// Query signals and entity names store a lowercased copy of what was
/// captured, so an exact value typed in its original case must still find
/// them, and a run that leaves one must not report itself clean.
#[tokio::test]
async fn an_exact_value_is_found_in_the_lowercased_copies() {
    const VALUE: &str = "Hunter2-Legacy-Secret";
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = scope(&store, "default", "alpha").await;
    let page_id = store
        .writer
        .upsert_page(NewPage {
            workspace_id: a.0,
            project_id: a.1,
            path: PagePath::new("notes/deploy.md").unwrap(),
            title: "deploy".into(),
            body: "how we deploy".into(),
            tier: Tier::Semantic,
            frontmatter_json: serde_json::json!({}),
            pinned: false,
            links: Vec::new(),
            author_id: None,
            expires_at: None,
            entities: vec![VALUE.into(), "postgres".into()],
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
    store
        .writer
        .record_query_page_signal(a.0, a.1, page_id, format!("login with {VALUE}"), None)
        .await
        .unwrap();
    let sanitizer = Sanitizer::builtin().with_literal(VALUE).unwrap();
    let folded = VALUE.to_lowercase();
    let copies = |store: &Store| -> (i64, i64) {
        let conn = raw(store);
        let like = format!("%{folded}%");
        let count = |sql: &str| conn.query_row(sql, params![like], |r| r.get(0)).unwrap();
        (
            count("SELECT count(*) FROM query_page_signals WHERE query_text LIKE ?1"),
            count("SELECT count(*) FROM entities WHERE name LIKE ?1"),
        )
    };
    assert_eq!(copies(&store), (1, 1), "control: both copies stored folded");

    for table in [RedactTable::QueryPageSignals, RedactTable::Entities] {
        let batch = RedactBatch {
            table,
            scope: Some(a),
            after: None,
            limit: 64,
        };
        let preview = store
            .reader
            .redact_stored_preview(batch, sanitizer.clone())
            .await
            .unwrap();
        assert_eq!(
            preview.rows_redacted, 1,
            "{table:?}: the copy was not found"
        );
        ai_memory_store::redact_stored_apply_batch(
            &store.reader,
            &store.writer,
            batch,
            sanitizer.clone(),
        )
        .await
        .unwrap();
        let rerun = store
            .reader
            .redact_stored_preview(batch, sanitizer.clone())
            .await
            .unwrap();
        assert_eq!(rerun.rows_redacted, 0, "{table:?}: a rerun found more");
    }
    assert_eq!(copies(&store), (0, 0), "a lowercased copy survived");
    let entities: Vec<String> = raw(&store)
        .prepare("SELECT name FROM entities WHERE project_id = ?1")
        .unwrap()
        .query_map(params![a.1.as_bytes()], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(entities, vec!["postgres".to_string()]);
}
