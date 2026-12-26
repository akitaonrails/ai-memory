//! `ReaderPool::find_redaction_targets`: the read-only search behind
//! `ai-memory redact`.

use std::collections::{BTreeMap, HashSet};

use ai_memory_core::{ProjectId, RedactionTarget, Sanitizer, SecretNeedle, WorkspaceId};
use ai_memory_store::{PageLocation, RedactionFindings, ReviewedPage, Store};
use rusqlite::{Connection, params};

const SECRET: &str = "CANARY-leak-4242";
const TOKEN: &str = "ghp_FAKE0123456789ABCDEFGHIJ0123";

fn id(n: u8) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[15] = n;
    b
}

fn uuid(n: u8) -> String {
    uuid::Uuid::from_bytes(id(n)).to_string()
}

const WS: u8 = 1;
const PROJECT: u8 = 2;

fn scope(store: &Store) -> Connection {
    let conn = Connection::open(store.db_path()).unwrap();
    conn.execute(
        "INSERT INTO workspaces (id, name, created_at) VALUES (?1, 'acme', 1)",
        params![&id(WS)[..]],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO projects (id, workspace_id, name, created_at) VALUES (?1, ?2, 'api', 1)",
        params![&id(PROJECT)[..], &id(WS)[..]],
    )
    .unwrap();
    conn
}

fn session(conn: &Connection, n: u8) {
    conn.execute(
        "INSERT INTO sessions (id, workspace_id, project_id, agent_kind, started_at) \
         VALUES (?1, ?2, ?3, 'codex', 1)",
        params![&id(n)[..], &id(WS)[..], &id(PROJECT)[..]],
    )
    .unwrap();
}

fn observation(conn: &Connection, n: u8, session: u8, body: &str) {
    conn.execute(
        "INSERT INTO observations \
         (id, session_id, workspace_id, project_id, kind, title, body, created_at) \
         VALUES (?1, ?2, ?3, ?4, 'note', 't', ?5, 1)",
        params![
            &id(n)[..],
            &id(session)[..],
            &id(WS)[..],
            &id(PROJECT)[..],
            body
        ],
    )
    .unwrap();
}

fn page(conn: &Connection, n: u8, path: &str, body: &str, latest: bool) {
    conn.execute(
        "INSERT INTO pages (id, workspace_id, project_id, path, title, tier, body, \
         body_sha256, is_latest, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, 'title', 'semantic', ?5, ?6, ?7, 1, 1)",
        params![
            &id(n)[..],
            &id(WS)[..],
            &id(PROJECT)[..],
            path,
            body,
            &[0u8; 32][..],
            latest
        ],
    )
    .unwrap();
}

fn location(path: &str) -> PageLocation {
    PageLocation {
        workspace: "acme".into(),
        project: "api".into(),
        path: path.into(),
    }
}

fn value() -> RedactionTarget {
    RedactionTarget::Value(SecretNeedle::new(SECRET).unwrap())
}

fn rules() -> RedactionTarget {
    RedactionTarget::Rules(Sanitizer::builtin())
}

async fn find(store: &Store, target: RedactionTarget) -> RedactionFindings {
    store
        .reader
        .find_redaction_targets(target, HashSet::new())
        .await
        .unwrap()
}

#[tokio::test]
async fn reports_every_table_holding_the_value_with_its_session_and_page() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let conn = scope(&store);
    for n in [10, 11, 12, 13] {
        session(&conn, n);
    }
    observation(&conn, 20, 10, SECRET);
    observation(&conn, 21, 10, &format!("again {SECRET}"));
    conn.execute(
        "INSERT INTO handoffs (id, workspace_id, project_id, from_session_id, from_agent, \
         summary, created_at) VALUES (?1, ?2, ?3, ?4, 'codex', ?5, 1)",
        params![
            &id(30)[..],
            &id(WS)[..],
            &id(PROJECT)[..],
            &id(11)[..],
            SECRET
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO agent_messages (id, from_workspace_id, from_project_id, from_agent, \
         from_session_id, to_workspace_id, to_project_id, body, created_at) \
         VALUES (?1, ?2, ?3, 'codex', ?4, ?2, ?3, ?5, 1)",
        params![
            &id(31)[..],
            &id(WS)[..],
            &id(PROJECT)[..],
            &id(12)[..],
            SECRET
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO workstreams (id, workspace_id, project_id, repo_fingerprint, \
         worktree_fingerprint, name, cwd, created_at, selected_at, updated_at) \
         VALUES (?1, ?2, ?3, 'r', 'w', 'n', '/w', 1, 1, 1)",
        params![&id(32)[..], &id(WS)[..], &id(PROJECT)[..]],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO workstream_events (workstream_id, sequence, event_id, agent_kind, \
         native_session_id, kind, content, created_at) \
         VALUES (?1, 1, 'e', 'codex', 's', 'message', ?2, 1)",
        params![&id(32)[..], SECRET],
    )
    .unwrap();
    // A superseded version counts: `restore-page` can make it current again.
    page(&conn, 40, "notes/old.md", SECRET, false);
    page(&conn, 41, "notes/clean.md", "nothing here", true);
    conn.execute(
        "INSERT INTO page_feedback (id, page_id, workspace_id, project_id, kind, reason, \
         salience_after, created_at) VALUES (?1, ?2, ?3, ?4, 'wrong', ?5, 1.0, 1)",
        params![
            &id(42)[..],
            &id(41)[..],
            &id(WS)[..],
            &id(PROJECT)[..],
            SECRET
        ],
    )
    .unwrap();

    let findings = find(&store, value()).await;

    let expected: BTreeMap<String, u64> = [
        ("agent_messages", 1),
        ("handoffs", 1),
        ("observations", 2),
        ("page_feedback", 1),
        ("pages", 1),
        ("workstream_events", 1),
    ]
    .into_iter()
    .map(|(table, rows)| (table.to_string(), rows))
    .collect();
    // The full-text indexes hold the same text and are not counted.
    assert_eq!(findings.tables, expected);
    assert_eq!(
        findings.sessions.into_iter().collect::<Vec<_>>(),
        [uuid(10), uuid(11), uuid(12)]
    );
    assert_eq!(
        findings.pages.into_iter().collect::<Vec<_>>(),
        [location("notes/clean.md"), location("notes/old.md")]
    );
}

#[tokio::test]
async fn searches_columns_and_tables_added_after_this_code_was_written() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let conn = scope(&store);
    conn.execute_batch(
        "ALTER TABLE projects ADD COLUMN added_later TEXT; \
         CREATE TABLE added_table (note TEXT);",
    )
    .unwrap();
    conn.execute("UPDATE projects SET added_later = ?1", [SECRET])
        .unwrap();
    conn.execute("INSERT INTO added_table (note) VALUES (?1)", [SECRET])
        .unwrap();

    let findings = find(&store, value()).await;

    assert_eq!(
        findings.tables.keys().collect::<Vec<_>>(),
        ["added_table", "projects"]
    );
}

#[tokio::test]
async fn masks_a_page_path_that_holds_what_was_searched_for() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let conn = scope(&store);
    page(&conn, 40, &format!("notes/{SECRET}.md"), "body", true);
    page(&conn, 41, &format!("notes/{TOKEN}.md"), "body", true);

    let by_value = find(&store, value()).await;
    assert_eq!(
        by_value.pages.into_iter().collect::<Vec<_>>(),
        [location("notes/[REDACTED].md")]
    );

    let by_rules = find(&store, rules()).await;
    let json = serde_json::to_string(&by_rules).unwrap();
    assert!(
        json.contains("[REDACTED:") && !json.contains(TOKEN),
        "{json}"
    );
}

#[tokio::test]
async fn rules_skip_the_content_of_a_reviewed_version_only() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let conn = scope(&store);
    let body = format!("reviewed {TOKEN}");
    let changed = format!("edited since {TOKEN}");
    page(&conn, 40, "notes/a.md", &body, false);
    page(&conn, 41, "notes/a.md", &changed, true);
    let reviewed: HashSet<ReviewedPage> = [ReviewedPage {
        workspace_id: WorkspaceId::from_slice(&id(WS)).unwrap(),
        project_id: ProjectId::from_slice(&id(PROJECT)).unwrap(),
        path: "notes/a.md".into(),
        body: body.clone(),
    }]
    .into();

    let findings = store
        .reader
        .find_redaction_targets(rules(), reviewed.clone())
        .await
        .unwrap();
    assert_eq!(findings.tables["pages"], 1);
    assert_eq!(findings.reviewed_pages_skipped, 1);

    // A value known to have leaked is reported whatever an earlier review said.
    let by_value = RedactionTarget::Value(SecretNeedle::new(TOKEN).unwrap());
    let findings = store
        .reader
        .find_redaction_targets(by_value, reviewed)
        .await
        .unwrap();
    assert_eq!(findings.tables["pages"], 2);
    assert_eq!(findings.reviewed_pages_skipped, 0);
}

#[tokio::test]
async fn hashes_of_credentials_are_not_searched() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let conn = scope(&store);
    conn.execute(
        "INSERT INTO users (id, username, role, password_hash, created_at) \
         VALUES (?1, 'alice', 'user', ?2, 1)",
        params![&id(50)[..], SECRET],
    )
    .unwrap();

    assert_eq!(find(&store, value()).await, RedactionFindings::default());
}
