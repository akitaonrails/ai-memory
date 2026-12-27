//! `POST /admin/redact` (#3279) rewrites stored text, which cannot be undone,
//! so it gets the adversarial treatment `docs/security-boundaries.md` asks
//! for: a write without `confirm` is refused, `dry_run` beats `confirm`, a
//! partial or unknown scope is refused before anything is read, another
//! project is never touched, and `allow_text` stays root-only. Each refusal
//! has a legitimate control next to it.
//!
//! The canary goes in through the built-in sanitizer, which does not know
//! it, and is redacted by a sanitizer carrying a new rule: the upgrade an
//! operator makes after a leak.

use ai_memory_consolidate::{DEFAULT_CONTRADICTION_SIM_HIGH, DEFAULT_CONTRADICTION_SIM_LOW};
use ai_memory_core::{
    AgentKind, AuthLevel, NewObservation, NewSession, ObservationKind, PagePath, ProjectId,
    SanitizeConfig, Sanitized, Sanitizer, SessionId, Tier, WorkspaceId,
};
use ai_memory_mcp::{AdminState, admin_router};
use ai_memory_store::{DecayParams, Store};
use ai_memory_wiki::{Wiki, WritePageRequest};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;

use super::common::post;

const CANARY: &str = "CANARY-legacy-0123456789";

fn new_rule() -> Sanitizer {
    Sanitizer::new(&SanitizeConfig {
        extra_patterns: vec!["CANARY-[a-z]+-[0-9]+".into()],
        allowlist: Vec::new(),
    })
    .unwrap()
}

/// State whose wiki still runs the built-in rules, for planting.
fn make_state(tmp: &TempDir) -> (AdminState, Store) {
    let store = Store::open(tmp.path()).unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone())
        .unwrap()
        .with_store_reader(store.reader.clone());
    let db_path = store.db_path().to_path_buf();
    let state = AdminState {
        compact_jobs: Default::default(),
        ingest_metrics: std::sync::Arc::new(ai_memory_core::IngestMetrics::default()),
        mcp_metrics: std::sync::Arc::new(ai_memory_mcp::McpMetrics::default()),
        writer: store.writer.clone(),
        reader: store.reader.clone(),
        wiki,
        llm_providers: ai_memory_llm::LlmProviders {
            default: None,
            overrides: Default::default(),
        },
        auto_improve_require_approval: false,
        auto_improve_require_approval_prefixes: Vec::new(),
        auto_improve_review_config: Default::default(),
        embedder: None,
        provider_health: ai_memory_llm::ProviderHealth::default(),
        decay_params: DecayParams::default(),
        contradiction_band_min: DEFAULT_CONTRADICTION_SIM_LOW,
        contradiction_band_max: DEFAULT_CONTRADICTION_SIM_HIGH,
        data_dir: tmp.path().to_path_buf(),
        bind: "127.0.0.1:0".to_string(),
        home_dir: None,
        bootstrap_gate: ai_memory_mcp::BootstrapGate::default(),
        token_pepper: None,
        active_project: ai_memory_core::ActiveProject::new(),
        scope_invalidator: None,
        trusted_proxy_identity: false,
        db_path,
    };
    (state, store)
}

/// The same server after the operator added the rule.
fn upgraded(state: &AdminState) -> AdminState {
    let mut state = state.clone();
    state.wiki = state.wiki.clone().with_sanitizer(new_rule());
    state
}

async fn write(state: &AdminState, ws: WorkspaceId, proj: ProjectId, path: &str, body: &str) {
    let frontmatter = json!({ "title": "Deploy notes" });
    write_with(state, ws, proj, path, body, frontmatter).await;
}

async fn write_with(
    state: &AdminState,
    ws: WorkspaceId,
    proj: ProjectId,
    path: &str,
    body: &str,
    frontmatter: serde_json::Value,
) {
    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new(path).unwrap(),
            frontmatter,
            body: body.into(),
            tier: Tier::Semantic,
            pinned: false,
            title: None,
            admission_ctx: None,
            author_id: None,
            evidence: Vec::new(),
            actor: ai_memory_core::ActorContext::anonymous(),
            trust_class: None,
        })
        .await
        .unwrap();
}

/// Plant the canary in a project: an observation and a page with one
/// superseded version.
async fn plant(state: &AdminState, project: &str) -> (WorkspaceId, ProjectId) {
    let ws = state
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let proj = state
        .writer
        .get_or_create_project(ws, project.to_string(), None)
        .await
        .unwrap();
    let sid = SessionId::new();
    state
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: sid,
            workspace_id: ws,
            project_id: proj,
            agent_kind: AgentKind::ClaudeCode,
            cwd: Some("/repo".into()),
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    state
        .writer
        .insert_observation(Sanitized::new(
            NewObservation {
                occurred_at: None,
                session_id: sid,
                workspace_id: ws,
                project_id: proj,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "prompt".into(),
                body: format!("export DB={CANARY}"),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
            &Sanitizer::builtin(),
        ))
        .await
        .unwrap();
    write(
        state,
        ws,
        proj,
        "notes/deploy.md",
        &format!("v1 {CANARY}\n"),
    )
    .await;
    write(
        state,
        ws,
        proj,
        "notes/deploy.md",
        &format!("v2 {CANARY}\n"),
    )
    .await;
    (ws, proj)
}

/// Rows in `project` still holding the canary, across observations and
/// every page version.
fn canary_rows(store: &Store, proj: ProjectId) -> i64 {
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    let like = format!("%{CANARY}%");
    conn.query_row(
        "SELECT (SELECT count(*) FROM observations WHERE body LIKE ?1 AND project_id = ?2) \
              + (SELECT count(*) FROM pages WHERE body LIKE ?1 AND project_id = ?2)",
        rusqlite::params![like, proj.as_bytes()],
        |r| r.get(0),
    )
    .unwrap()
}

fn file_body(state: &AdminState, ws: WorkspaceId, proj: ProjectId) -> String {
    state
        .wiki
        .read_page(ws, proj, &PagePath::new("notes/deploy.md").unwrap())
        .unwrap()
        .body
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

fn table(report: &serde_json::Value, name: &str) -> u64 {
    report["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["table"] == name)
        .unwrap_or_else(|| panic!("no {name} in {report}"))["rows_redacted"]
        .as_u64()
        .unwrap()
}

#[tokio::test]
async fn a_write_without_confirm_is_refused_and_a_preview_changes_nothing() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp);
    let (ws, proj) = plant(&state, "alpha").await;
    let state = upgraded(&state);
    let before = canary_rows(&store, proj);
    assert_eq!(before, 3);

    for body in [
        json!({ "mode": "rescrub" }),
        json!({ "mode": "rescrub", "confirm": false, "dry_run": false }),
    ] {
        let resp = post(state.clone(), "/admin/redact", body).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert!(
            body_json(resp).await["error"]
                .as_str()
                .unwrap()
                .contains("confirm")
        );
    }
    // An unknown mode is refused too, rather than guessed at.
    let resp = post(state.clone(), "/admin/redact", json!({ "dry_run": true })).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // `dry_run` beats `confirm`: still only a preview.
    let resp = post(
        state.clone(),
        "/admin/redact",
        json!({ "mode": "rescrub", "dry_run": true, "confirm": true }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let report = body_json(resp).await;
    assert_eq!(report["dry_run"], true);
    assert_eq!(table(&report, "observations"), 1);
    assert_eq!(table(&report, "live_pages"), 1);
    assert_eq!(table(&report, "page_history"), 1);
    assert_eq!(report["kinds"][0]["kind"], "custom");
    let text = report.to_string();
    assert!(
        !text.contains(CANARY),
        "the report must never carry the value"
    );
    assert!(text.contains("notes/deploy.md"), "{text}");

    assert_eq!(canary_rows(&store, proj), before);
    assert!(file_body(&state, ws, proj).contains(CANARY));
}

#[tokio::test]
async fn confirm_redacts_rows_history_and_the_page_file_and_a_rerun_is_a_no_op() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp);
    let (ws, proj) = plant(&state, "alpha").await;
    let state = upgraded(&state);

    let resp = post(
        state.clone(),
        "/admin/redact",
        json!({ "mode": "rescrub", "confirm": true }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let report = body_json(resp).await;
    assert_eq!(report["dry_run"], false);
    assert_eq!(report["pages_rewritten"], 1, "{report}");
    assert!(report["page_failures"].as_array().unwrap().is_empty());
    assert!(
        report["checkpoint"].is_string(),
        "one git checkpoint: {report}"
    );
    // Both old versions: v1, and v2 which the rewrite just superseded.
    assert_eq!(table(&report, "page_history"), 2);

    assert_eq!(canary_rows(&store, proj), 0);
    let body = file_body(&state, ws, proj);
    assert!(
        !body.contains(CANARY) && body.contains("[REDACTED:custom]"),
        "{body}"
    );

    let again = body_json(
        post(
            state.clone(),
            "/admin/redact",
            json!({ "mode": "rescrub", "confirm": true }),
        )
        .await,
    )
    .await;
    assert_eq!(again["pages_rewritten"], 0);
    for t in again["tables"].as_array().unwrap() {
        assert_eq!(t["rows_redacted"], 0, "{again}");
    }
}

#[tokio::test]
async fn a_scoped_run_refuses_a_bad_scope_and_never_touches_another_project() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp);
    let (_ws, alpha) = plant(&state, "alpha").await;
    let (ws, beta) = plant(&state, "beta").await;
    let state = upgraded(&state);

    for (body, status) in [
        (
            json!({ "mode": "rescrub", "dry_run": true, "workspace": "default" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "mode": "rescrub", "dry_run": true, "project": "alpha" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "mode": "rescrub", "dry_run": true, "workspace": "default", "project": " " }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "mode": "rescrub", "confirm": true, "workspace": "default", "project": "ghost" }),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let resp = post(state.clone(), "/admin/redact", body.clone()).await;
        assert_eq!(resp.status(), status, "{body}");
    }
    assert_eq!(
        canary_rows(&store, alpha),
        3,
        "a refused request wrote nothing"
    );

    let resp = post(
        state.clone(),
        "/admin/redact",
        json!({ "mode": "rescrub", "confirm": true, "workspace": "default", "project": "alpha" }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let report = body_json(resp).await;
    assert!(
        report["locations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| l["project"] == "alpha"),
        "{report}"
    );
    assert_eq!(canary_rows(&store, alpha), 0);
    assert_eq!(canary_rows(&store, beta), 3, "beta must be untouched");
    assert!(file_body(&state, ws, beta).contains(CANARY));
}

async fn post_as(state: AdminState, level: AuthLevel, body: serde_json::Value) -> StatusCode {
    let mut request = Request::builder()
        .method("POST")
        .uri("/admin/redact")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    request.extensions_mut().insert(level);
    admin_router(state).oneshot(request).await.unwrap().status()
}

/// `allow_text` keeps a match the operator reviewed, so like
/// `write-page --allow-text` it needs root even on a single-user server.
#[tokio::test]
async fn allow_text_is_root_only_and_keeps_the_reviewed_text() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp);
    let (_ws, proj) = plant(&state, "alpha").await;
    let state = upgraded(&state);
    let body = json!({ "mode": "rescrub", "confirm": true, "allow_text": ["CANARY-legacy"] });

    assert_eq!(
        post_as(state.clone(), AuthLevel::Anonymous, body.clone()).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_as(state.clone(), AuthLevel::User, body.clone()).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        canary_rows(&store, proj),
        3,
        "a refused exemption wrote nothing"
    );

    assert_eq!(
        post_as(state.clone(), AuthLevel::Root, body).await,
        StatusCode::OK
    );
    assert_eq!(canary_rows(&store, proj), 3, "the reviewed text was kept");

    // Control: the same run without the exemption redacts.
    assert_eq!(
        post_as(
            state,
            AuthLevel::Anonymous,
            json!({ "mode": "rescrub", "confirm": true })
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(canary_rows(&store, proj), 0);
}

async fn post_json_as(
    state: AdminState,
    level: AuthLevel,
    body: serde_json::Value,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method("POST")
        .uri("/admin/redact")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    request.extensions_mut().insert(level);
    let resp = admin_router(state).oneshot(request).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn incomplete(report: &serde_json::Value) -> Vec<String> {
    report["incomplete"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

/// A pending proposal whose body holds the canary, with its sidecar file.
async fn stage_proposal(
    state: &AdminState,
    ws: WorkspaceId,
    proj: ProjectId,
) -> std::path::PathBuf {
    use sha2::Digest;
    let conn = rusqlite::Connection::open(&state.db_path).unwrap();
    let run = ai_memory_core::AutoImproveRunId::new();
    let id = ai_memory_core::AutoImproveProposalId::new();
    let body = format!("Rotate {CANARY} before deploys.\n");
    conn.execute(
        "INSERT INTO auto_improve_runs (id, workspace_id, project_id, proposal_actor_json, created_at) \
         VALUES (?1, ?2, ?3, '{}', 1)",
        rusqlite::params![run.as_bytes().to_vec(), ws.as_bytes(), proj.as_bytes()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO auto_improve_proposals (id, run_id, workspace_id, project_id, status, \
           operation, target_path, kind, title, confidence, rationale, body_markdown, \
           body_sha256, artifact_path, staged_at) \
         VALUES (?1, ?2, ?3, ?4, 'pending', 'create', 'gotchas/deploy.md', 'gotcha', 'Deploy', \
           0.5, 'seen twice', ?5, ?6, ?7, 1)",
        rusqlite::params![
            id.as_bytes().to_vec(),
            run.as_bytes().to_vec(),
            ws.as_bytes(),
            proj.as_bytes(),
            body,
            sha2::Sha256::digest(body.as_bytes()).to_vec(),
            format!("_pending/auto-improve/{id}.md"),
        ],
    )
    .unwrap();
    state
        .wiki
        .write_auto_improve_sidecar(ws, proj, id)
        .await
        .unwrap()
}

/// The report says what is left and where only a scan reaches, and a run
/// that leaves nothing any server can see is the only one called complete.
#[tokio::test]
async fn the_report_names_every_copy_left_and_only_a_clean_run_is_complete() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp);
    let (ws, proj) = plant(&state, "alpha").await;
    // Old versions reach git history before the rule exists.
    state
        .wiki
        .commit_all_async("before the rule")
        .await
        .unwrap();
    let sidecar = stage_proposal(&state, ws, proj).await;
    assert!(std::fs::read_to_string(&sidecar).unwrap().contains(CANARY));
    let root = state.wiki.project_root(ws, proj);
    let ledger = root.join("log-2025-01.md");
    std::fs::write(
        &ledger,
        format!("## [2025-01-03T10:00:00Z] user-prompt | k={CANARY}\n"),
    )
    .unwrap();
    // A managed-run transcript segment, and a recorded path that tries to
    // leave `raw/`: the second must never be opened.
    let segments = tmp.path().join("raw/workstreams/w/segments");
    std::fs::create_dir_all(&segments).unwrap();
    // An earlier line that is not UTF-8 must not end the scan.
    let mut segment = b"{\"content\":\"\xff\xfe\"}\n".to_vec();
    segment.extend_from_slice(format!("{{\"content\":\"{CANARY}\"}}\n").as_bytes());
    std::fs::write(segments.join("run.jsonl"), segment).unwrap();
    std::fs::write(tmp.path().join("outside.jsonl"), CANARY).unwrap();
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        let workstream = ai_memory_core::WorkstreamId::new();
        // A segment that no event records, as a repeated upload leaves.
        let own = format!("raw/workstreams/{workstream}/segments");
        std::fs::create_dir_all(tmp.path().join(&own)).unwrap();
        std::fs::write(tmp.path().join(&own).join("orphan.jsonl"), CANARY).unwrap();
        let wsid = workstream.as_bytes().to_vec();
        conn.execute(
            "INSERT INTO workstreams (id, workspace_id, project_id, repo_fingerprint, \
               worktree_fingerprint, name, cwd, created_at, selected_at, updated_at) \
             VALUES (?1, ?2, ?3, 'r', 'w', 'main', '/repo', 1, 1, 1)",
            rusqlite::params![wsid, ws.as_bytes(), proj.as_bytes()],
        )
        .unwrap();
        for (seq, path) in [
            (1, "workstreams/w/segments/run.jsonl"),
            (2, "../outside.jsonl"),
        ] {
            conn.execute(
                "INSERT INTO workstream_events (workstream_id, sequence, event_id, agent_kind, \
                   native_session_id, kind, role, content, metadata_json, segment_path, created_at) \
                 VALUES (?1, ?2, ?3, 'codex', 'n', 'message', 'user', 'clean', '{}', ?4, 1)",
                rusqlite::params![wsid, seq, format!("e{seq}"), path],
            )
            .unwrap();
        }
    }
    let base = state.clone();
    let state = upgraded(&state);

    let preview = body_json(
        post(
            state.clone(),
            "/admin/redact",
            json!({ "mode": "rescrub", "dry_run": true }),
        )
        .await,
    )
    .await;
    assert_eq!(preview["complete"], false);
    let reasons = incomplete(&preview);
    for want in ["matches_found", "git_history", "raw_segments"] {
        assert!(
            reasons.iter().any(|r| r == want),
            "{want} missing: {preview}"
        );
    }
    let kinds: Vec<&str> = preview["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        vec!["auto_improve_sidecar", "event_ledger"],
        "{preview}"
    );
    let uncovered = preview["uncovered"].to_string();
    assert!(
        uncovered.contains("raw/workstreams/w/segments/run.jsonl"),
        "{uncovered}"
    );
    assert!(uncovered.contains("segments/orphan.jsonl"), "{uncovered}");
    assert!(
        !uncovered.contains("outside"),
        "a path outside raw/ was opened: {uncovered}"
    );
    assert!(uncovered.contains("notes/deploy.md"), "{uncovered}");
    assert!(!preview.to_string().contains(CANARY));
    assert_eq!(table(&preview, "auto_improve_proposals"), 1);

    let applied = body_json(
        post(
            state.clone(),
            "/admin/redact",
            json!({ "mode": "rescrub", "confirm": true }),
        )
        .await,
    )
    .await;
    let reasons = incomplete(&applied);
    assert!(!reasons.iter().any(|r| r == "matches_remain"), "{applied}");
    assert_eq!(
        applied["remaining"],
        json!({ "rows": 0, "pages": 0, "files": 0 })
    );
    for want in ["git_history", "raw_segments", "free_pages"] {
        assert!(
            reasons.iter().any(|r| r == want),
            "{want} missing: {applied}"
        );
    }
    assert!(!std::fs::read_to_string(&sidecar).unwrap().contains(CANARY));
    assert!(!std::fs::read_to_string(&ledger).unwrap().contains(CANARY));
    assert!(
        applied["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["rewritten"] == true)
    );

    // A page the run could not rewrite is left, and the scan after the
    // apply says so.
    let (ws2, proj2) = plant(&base, "beta").await;
    std::fs::remove_file(state.wiki.project_root(ws2, proj2).join("notes/deploy.md")).unwrap();
    let report = body_json(
        post(
            state.clone(),
            "/admin/redact",
            json!({ "mode": "rescrub", "confirm": true, "workspace": "default", "project": "beta" }),
        )
        .await,
    )
    .await;
    assert_eq!(
        report["page_failures"][0]["reason"], "file_missing",
        "{report}"
    );
    assert_eq!(report["remaining"]["pages"], 1, "{report}");
    assert!(incomplete(&report).iter().any(|r| r == "matches_remain"));

    // Control: a project whose history never held the value, compacted in
    // the same request, is complete.
    let (_ws3, proj3) = plant(&base, "gamma").await;
    let report = body_json(
        post(
            state.clone(),
            "/admin/redact",
            json!({ "mode": "rescrub", "confirm": true, "compact": true,
                    "workspace": "default", "project": "gamma" }),
        )
        .await,
    )
    .await;
    assert!(report["compaction"].is_object(), "{report}");
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(canary_rows(&store, proj3), 0);
    let rerun = body_json(
        post(
            state.clone(),
            "/admin/redact",
            json!({ "mode": "rescrub", "dry_run": true, "workspace": "default", "project": "gamma" }),
        )
        .await,
    )
    .await;
    assert_eq!(
        rerun["complete"], true,
        "a clean preview is complete: {rerun}"
    );
}

/// `value` removes one exact credential no rule recognizes. It is root-only
/// on every install, and the value never comes back: not in a refusal, not
/// in a report, not in the audit log.
#[tokio::test]
async fn a_value_is_root_only_never_echoed_and_removed_everywhere() {
    const VALUE: &str = "hunter2-legacy-credential-value";
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp);
    let (ws, proj) = plant(&state, "alpha").await;
    write(&state, ws, proj, "notes/vault.md", &format!("pw {VALUE}\n")).await;
    write(
        &state,
        ws,
        proj,
        "notes/vault.md",
        &format!("pw2 {VALUE}\n"),
    )
    .await;
    let count = |store: &Store| -> i64 {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.query_row(
            "SELECT (SELECT count(*) FROM pages WHERE body LIKE ?1) \
                  + (SELECT count(*) FROM audit_log WHERE detail LIKE ?1)",
            rusqlite::params![format!("%{VALUE}%")],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(count(&store), 2, "control: no rule matches the value");
    let body = json!({ "mode": "rescrub", "confirm": true, "value": VALUE });

    for (level, want) in [
        (AuthLevel::Anonymous, StatusCode::UNAUTHORIZED),
        (AuthLevel::User, StatusCode::FORBIDDEN),
    ] {
        let (status, text) = post_json_as(state.clone(), level, body.clone()).await;
        assert_eq!(status, want, "{text}");
        assert!(!text.contains(VALUE), "{text}");
    }
    for bad in ["hunter2", " hunter2-legacy ", "two\nlines-value"] {
        let (status, text) = post_json_as(
            state.clone(),
            AuthLevel::Root,
            json!({ "mode": "rescrub", "confirm": true, "value": bad }),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{text}");
        assert!(
            !text.contains(bad.trim()),
            "a refusal echoed the value: {text}"
        );
    }
    assert_eq!(count(&store), 2, "a refused request wrote nothing");

    let (status, preview) = post_json_as(
        state.clone(),
        AuthLevel::Root,
        json!({ "mode": "rescrub", "dry_run": true, "value": VALUE }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!preview.contains(VALUE), "{preview}");
    assert!(preview.contains("\"literal\""), "{preview}");
    assert_eq!(count(&store), 2, "a preview must not write");

    let (status, report) = post_json_as(state.clone(), AuthLevel::Root, body).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert!(!report.contains(VALUE), "{report}");
    assert_eq!(count(&store), 0);
    let file = state
        .wiki
        .read_page(ws, proj, &PagePath::new("notes/vault.md").unwrap())
        .unwrap()
        .body;
    assert!(file.contains("[REDACTED:literal]"), "{file}");
    // The run is audited: one row per apply, counts and flags only.
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    let rows: Vec<String> = conn
        .prepare("SELECT detail FROM audit_log WHERE op = 'redact_rescrub'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 1, "one row for the one apply: {rows:?}");
    let detail: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(detail["literal"], true, "{detail}");
    assert_eq!(detail["scope"], "all");
    assert!(detail["pages_rewritten"].as_u64().unwrap() >= 1, "{detail}");
    let anywhere: i64 = conn
        .query_row(
            "SELECT count(*) FROM audit_log WHERE detail LIKE ?1 OR op LIKE ?1",
            rusqlite::params![format!("%{VALUE}%")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(anywhere, 0, "the value reached the audit log");
}

/// A client that gives up (a disconnect, a proxy timeout) drops the request
/// future at its first await. The run lives on its own task, so it still
/// finishes: every page write completes and the audit row is written.
#[tokio::test]
async fn a_dropped_request_still_finishes_the_run() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp);
    let (ws, proj) = plant(&state, "alpha").await;
    let state = upgraded(&state);

    let request = crate::redact::handle_redact(
        axum::extract::State(std::sync::Arc::new(state.clone())),
        None,
        Some(axum::Extension(AuthLevel::Root)),
        axum::http::HeaderMap::new(),
        axum::Json(serde_json::from_value(json!({ "mode": "rescrub", "confirm": true })).unwrap()),
    );
    // Polled once, then dropped: the client is gone.
    let dropped = tokio::time::timeout(std::time::Duration::ZERO, request).await;
    assert!(dropped.is_err(), "the run should not finish in one poll");

    let audited = || -> i64 {
        rusqlite::Connection::open(store.db_path())
            .unwrap()
            .query_row(
                "SELECT count(*) FROM audit_log WHERE op = 'redact_rescrub'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    for _ in 0..200 {
        if audited() == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(audited(), 1, "the run did not finish after the drop");
    assert_eq!(canary_rows(&store, proj), 0);
    assert!(!file_body(&state, ws, proj).contains(CANARY));
}

/// A project whose wiki files cannot be read must never let a run call
/// itself complete: the run cannot know whether its ledgers hold a match.
/// The project is named in the report (never the error text), on a preview
/// and on an apply, scoped or not. A clean project is the control.
#[tokio::test]
async fn a_project_whose_files_cannot_be_read_is_never_complete() {
    let tmp = TempDir::new().unwrap();
    let (base, _store) = make_state(&tmp);
    let ws = base
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let mut roots = Vec::new();
    for name in ["clean", "broken"] {
        let proj = base
            .writer
            .get_or_create_project(ws, name.to_string(), None)
            .await
            .unwrap();
        roots.push(base.wiki.project_root(ws, proj));
    }
    std::fs::create_dir_all(&roots[0]).unwrap();
    // A file where the project directory should be: listing it fails with
    // an error that is not "not found", on every platform.
    std::fs::create_dir_all(roots[1].parent().unwrap()).unwrap();
    std::fs::write(&roots[1], b"not a directory").unwrap();
    let state = upgraded(&base);

    let run = |body: serde_json::Value| {
        let state = state.clone();
        async move { body_json(post(state, "/admin/redact", body).await).await }
    };
    let scoped = |project: &str, apply: bool| {
        if apply {
            json!({ "mode": "rescrub", "confirm": true,
                    "workspace": "default", "project": project })
        } else {
            json!({ "mode": "rescrub", "dry_run": true,
                    "workspace": "default", "project": project })
        }
    };

    // Control: the clean project, previewed and applied, is complete.
    for apply in [false, true] {
        let report = run(scoped("clean", apply)).await;
        assert_eq!(report["complete"], true, "{report}");
        assert_eq!(report["files_unreadable"], json!([]), "{report}");
    }

    for body in [
        scoped("broken", false),
        scoped("broken", true),
        json!({ "mode": "rescrub", "dry_run": true }),
        json!({ "mode": "rescrub", "confirm": true }),
    ] {
        let report = run(body.clone()).await;
        assert_eq!(report["complete"], false, "{body}: {report}");
        assert!(
            incomplete(&report).iter().any(|r| r == "files_unreadable"),
            "{body}: {report}"
        );
        let unreadable = report["files_unreadable"].as_array().unwrap();
        assert!(
            unreadable.contains(&json!({
                "kind": "event_ledger", "workspace": "default", "project": "broken"
            })),
            "{body}: {report}"
        );
        assert!(
            unreadable.iter().all(|u| u["project"] == "broken"),
            "only the failing project is named: {report}"
        );
        assert!(
            !report.to_string().contains("not a directory")
                && !report.to_string().contains(&*tmp.path().to_string_lossy()),
            "no error text or local path in the report: {report}"
        );
    }
}

/// Raw bytes of the database file and its WAL.
fn database_files_hold(store: &Store, needle: &str) -> bool {
    let wal = std::path::PathBuf::from(format!("{}-wal", store.db_path().display()));
    [store.db_path().to_path_buf(), wal].iter().any(|path| {
        std::fs::read(path).is_ok_and(|bytes| {
            bytes
                .windows(needle.len())
                .any(|window| window == needle.as_bytes())
        })
    })
}

/// An apply without `compact` leaves the old bytes in the database file. The
/// next run finds no row to rewrite, and must still say so, and still
/// compact when asked, until the bytes are really gone.
#[tokio::test]
async fn a_rerun_after_an_uncompacted_apply_is_incomplete_until_it_compacts() {
    let tmp = TempDir::new().unwrap();
    let (base, store) = make_state(&tmp);
    plant(&base, "alpha").await;
    let state = upgraded(&base);
    let run = |body: serde_json::Value| {
        let state = state.clone();
        async move { body_json(post(state, "/admin/redact", body).await).await }
    };

    let applied = run(json!({ "mode": "rescrub", "confirm": true })).await;
    assert_eq!(incomplete(&applied), ["free_pages"], "{applied}");
    assert!(
        database_files_hold(&store, CANARY),
        "control: the old bytes are still in the file"
    );

    for body in [
        json!({ "mode": "rescrub", "dry_run": true }),
        json!({ "mode": "rescrub", "confirm": true }),
    ] {
        let again = run(body).await;
        assert_eq!(incomplete(&again), ["free_pages"], "{again}");
        assert_eq!(again["complete"], false);
    }

    let compacted = run(json!({ "mode": "rescrub", "confirm": true, "compact": true })).await;
    assert!(compacted["compaction"].is_object(), "{compacted}");
    assert_eq!(compacted["complete"], true, "{compacted}");
    assert!(!database_files_hold(&store, CANARY));

    // Nothing is owed any more, with or without `compact`.
    let idle = run(json!({ "mode": "rescrub", "confirm": true })).await;
    assert_eq!(idle["complete"], true, "{idle}");
}

/// Page paths, project names and git paths are not rewritten, so one holding
/// the credential stays; the report and the log must say where it is without
/// printing it.
#[tokio::test]
async fn a_name_holding_the_value_is_masked_in_the_report_and_the_log() {
    let tmp = TempDir::new().unwrap();
    let (base, _store) = make_state(&tmp);
    let project = format!("app-{CANARY}");
    let (ws, proj) = plant(&base, &project).await;
    let leaky = format!("ops/{CANARY}.md");
    write(&base, ws, proj, &leaky, &format!("k={CANARY}\n")).await;
    base.wiki.commit_all_async("before the rule").await.unwrap();
    // The rewrite of the leaky page fails, and is logged.
    let file = base.wiki.project_root(ws, proj).join(&leaky);
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let state = upgraded(&base);

    let logs = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer({
            let logs = logs.clone();
            move || logs.clone()
        })
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    for body in [
        json!({ "mode": "rescrub", "dry_run": true }),
        json!({ "mode": "rescrub", "confirm": true,
                "workspace": "default", "project": project }),
    ] {
        let report = body_json(post(state.clone(), "/admin/redact", body).await).await;
        assert_eq!(report["complete"], false);
        assert!(!report.to_string().contains(CANARY), "{report}");
        let locations = report["locations"].as_array().unwrap();
        assert!(
            locations
                .iter()
                .any(|l| l["record"] == "ops/[REDACTED:name]" && l["project"] == "[REDACTED:name]"),
            "the location still says where to look: {report}"
        );
        // Control: a name that carries nothing is printed whole.
        assert!(
            locations.iter().any(|l| l["record"] == "notes/deploy.md"),
            "{report}"
        );
        assert!(
            report["uncovered"].to_string().contains("[REDACTED:name]"),
            "{report}"
        );
        assert!(
            incomplete(&report).iter().any(|r| r == "names_match"),
            "{report}"
        );
        assert!(
            report["names"]
                .as_array()
                .unwrap()
                .contains(&json!({ "table": "projects", "column": "name", "rows": 1 })),
            "{report}"
        );
        if report["dry_run"] == false {
            assert_eq!(
                report["page_failures"][0]["path"], "ops/[REDACTED:name]",
                "{report}"
            );
        }
    }
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let failure = logs
        .lines()
        .find(|line| line.contains("redact: page"))
        .expect("the failed rewrite is logged");
    assert!(!failure.contains(CANARY), "{failure}");
}

/// A page with neither a title nor a heading is titled after its file name.
/// Rewriting it must not take the value back from the path, or every run finds
/// the page again and stores one more version of it.
#[tokio::test]
async fn a_title_taken_from_a_path_that_holds_the_value_is_redacted_once() {
    let tmp = TempDir::new().unwrap();
    let (base, _store) = make_state(&tmp);
    let (ws, proj) = plant(&base, "alpha").await;
    let path = format!("ops/{CANARY}.md");
    write_with(&base, ws, proj, &path, "ordinary body\n", json!({})).await;
    let state = upgraded(&base);
    let apply = || async {
        let body = json!({ "mode": "rescrub", "confirm": true, "compact": true });
        body_json(post(state.clone(), "/admin/redact", body).await).await
    };

    let first = apply().await;
    assert_eq!(first["pages_rewritten"], 2, "{first}");
    // Git keeps the name as well, from the checkpoint of this very run.
    assert_eq!(
        incomplete(&first),
        ["names_match", "git_history"],
        "{first}"
    );
    assert_eq!(first["remaining"]["pages"], 0, "{first}");
    let page = base
        .wiki
        .read_page(ws, proj, &PagePath::new(&path).unwrap())
        .unwrap();
    assert_eq!(page.frontmatter["title"], "[REDACTED:custom]");
    // Control: a title that carries nothing is left as it was.
    let clean = base
        .wiki
        .read_page(ws, proj, &PagePath::new("notes/deploy.md").unwrap())
        .unwrap();
    assert_eq!(clean.frontmatter["title"], "Deploy notes");

    let second = apply().await;
    assert_eq!(second["pages_rewritten"], 0, "{second}");
    assert_eq!(
        incomplete(&second),
        ["names_match", "git_history"],
        "{second}"
    );
}

/// The report asks for the page a name match points at to be deleted. That
/// frees the bytes of its path without removing them, so the next run must
/// still ask for a compaction, and still say that git keeps the name.
#[tokio::test]
async fn deleting_the_page_a_name_match_points_at_still_owes_a_compaction() {
    let tmp = TempDir::new().unwrap();
    let (base, store) = make_state(&tmp);
    let (ws, proj) = plant(&base, "alpha").await;
    let path = format!("ops/{CANARY}.md");
    write(&base, ws, proj, &path, "ordinary body\n").await;
    let state = upgraded(&base);
    let run = |compact: bool| {
        let state = state.clone();
        let body = json!({ "mode": "rescrub", "confirm": true, "compact": compact });
        async move { body_json(post(state, "/admin/redact", body).await).await }
    };

    let named = run(true).await;
    assert!(
        incomplete(&named).contains(&"names_match".into()),
        "{named}"
    );
    state.wiki.commit_all_async("checkpoint").await.unwrap();
    state
        .wiki
        .delete_page(ws, proj, &PagePath::new(&path).unwrap(), None, None)
        .await
        .unwrap();
    assert!(database_files_hold(&store, CANARY), "control");

    let deleted = run(false).await;
    assert_eq!(
        incomplete(&deleted),
        ["git_history", "free_pages"],
        "{deleted}"
    );
    let compacted = run(true).await;
    assert_eq!(incomplete(&compacted), ["git_history"], "{compacted}");
    assert!(
        compacted["uncovered"]
            .to_string()
            .contains("ops/[REDACTED:name]"),
        "{compacted}"
    );
    assert!(!database_files_hold(&store, CANARY));
}

/// Deleted text is still in the database file: a run that finds nothing to
/// rewrite is not complete until a compaction, and `compact` runs one.
#[tokio::test]
async fn compact_runs_when_asked_even_if_nothing_matches() {
    let tmp = TempDir::new().unwrap();
    let (base, store) = make_state(&tmp);
    let writer = &store.writer;
    let ws = writer.get_or_create_workspace("default").await.unwrap();
    let proj = writer
        .get_or_create_project(ws, "alpha", None)
        .await
        .unwrap();
    write(&base, ws, proj, "notes/deploy.md", &format!("k={CANARY}\n")).await;
    let path = PagePath::new("notes/deploy.md").unwrap();
    base.wiki
        .delete_page(ws, proj, &path, None, None)
        .await
        .unwrap();
    assert!(database_files_hold(&store, CANARY), "control");

    // The delete itself owes the compaction, so a run without one says so.
    for body in [
        json!({ "mode": "rescrub", "dry_run": true }),
        json!({ "mode": "rescrub", "confirm": true }),
    ] {
        let report = body_json(post(upgraded(&base), "/admin/redact", body).await).await;
        assert_eq!(incomplete(&report), ["free_pages"], "{report}");
    }

    let body = json!({ "mode": "rescrub", "confirm": true, "compact": true });
    let report = body_json(post(upgraded(&base), "/admin/redact", body).await).await;
    assert!(report["compaction"].is_object(), "{report}");
    assert!(!database_files_hold(&store, CANARY));
}

/// Collects what a `tracing` subscriber writes.
#[derive(Clone, Default)]
struct LogBuffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Waits out the writer's five-second busy timeout.
mod slow {
    use super::*;

    /// A reader holding an old snapshot keeps the WAL checkpoint from finishing,
    /// so the database file keeps its old pages: the run must not call itself
    /// complete because the `VACUUM` succeeded.
    #[tokio::test]
    async fn a_checkpoint_blocked_by_a_reader_is_reported() {
        let tmp = TempDir::new().unwrap();
        let (base, store) = make_state(&tmp);
        plant(&base, "alpha").await;
        let state = upgraded(&base);
        let body = json!({ "mode": "rescrub", "confirm": true, "compact": true });

        let blocker = rusqlite::Connection::open(store.db_path()).unwrap();
        blocker
            .execute_batch("BEGIN; SELECT count(*) FROM observations;")
            .unwrap();
        let report = body_json(post(state.clone(), "/admin/redact", body.clone()).await).await;
        assert_eq!(incomplete(&report), ["wal_busy"], "{report}");
        assert!(
            database_files_hold(&store, CANARY),
            "control: the reader really held the old bytes back"
        );

        blocker.execute_batch("COMMIT;").unwrap();
        let report = body_json(post(state, "/admin/redact", body).await).await;
        assert_eq!(report["complete"], true, "{report}");
        assert!(!database_files_hold(&store, CANARY));
    }
}
