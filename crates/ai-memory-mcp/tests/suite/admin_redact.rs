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
    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new(path).unwrap(),
            frontmatter: json!({ "title": "Deploy notes" }),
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
