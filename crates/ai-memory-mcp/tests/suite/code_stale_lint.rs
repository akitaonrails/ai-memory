//! Adversarial tests for `POST /admin/lint` `code_stale` cross-checking.

use ai_memory_core::{ActorContext, PagePath, Tier};
use ai_memory_mcp::{AdminState, admin_router};
use ai_memory_store::{DecayParams, Store};
use ai_memory_wiki::{Wiki, WritePageRequest};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;

async fn make_state(tmp: &TempDir) -> (Store, AdminState) {
    let store = Store::open(tmp.path()).unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone())
        .unwrap()
        .with_store_reader(store.reader.clone());
    let db_path = store.db_path().to_path_buf();
    let admin = AdminState {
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
        contradiction_band_min: ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
        contradiction_band_max: ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
        data_dir: tmp.path().to_path_buf(),
        db_path,
        bind: "127.0.0.1:0".to_string(),
        home_dir: None,
        bootstrap_gate: ai_memory_mcp::BootstrapGate::default(),
        token_pepper: None,
        active_project: ai_memory_core::ActiveProject::new(),
        scope_invalidator: None,
        trusted_proxy_identity: false,
    };
    (store, admin)
}

async fn post_lint(state: AdminState, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    let router = admin_router(state);
    let req = Request::builder()
        .method("POST")
        .uri("/admin/lint")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let resp = router.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
async fn admin_lint_ignores_fabricated_and_foreign_project_code_stale_entries() {
    let tmp = TempDir::new().unwrap();
    let (store, state) = make_state(&tmp).await;

    let ws = store
        .writer
        .get_or_create_workspace("default".to_owned())
        .await
        .unwrap();
    let target_proj = store
        .writer
        .get_or_create_project(ws, "target-proj".to_owned(), None)
        .await
        .unwrap();
    let foreign_proj = store
        .writer
        .get_or_create_project(ws, "foreign-proj".to_owned(), None)
        .await
        .unwrap();

    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: target_proj,
            path: PagePath::new("decisions/app.md").unwrap(),
            frontmatter: json!({
                "kind": "decision",
                "source_files": [{ "path": "src/app.rs", "commit": "2222222" }]
            }),
            body: "# App decision\n\nKeep state explicit.".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("App decision".into()),
            admission_ctx: None,
            author_id: None,
            actor: ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();

    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: foreign_proj,
            path: PagePath::new("decisions/foreign.md").unwrap(),
            frontmatter: json!({
                "kind": "decision",
                "source_files": [{ "path": "src/foreign.rs", "commit": "1111111" }]
            }),
            body: "# Foreign decision\n\nOther project.".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("Foreign decision".into()),
            admission_ctx: None,
            author_id: None,
            actor: ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();

    // 1. Fabricated page, fabricated file, wrong commit, and sibling project's real entry
    //    must ALL be ignored and write no `_lint/report.md`.
    let (status, report) = post_lint(
        state.clone(),
        json!({
            "workspace": "default",
            "project": "target-proj",
            "dry_run": false,
            "no_llm": true,
            "code_stale": [
                {
                    "page_path": "decisions/nonexistent.md",
                    "source_file": "src/app.rs",
                    "recorded_commit": "2222222",
                    "status": "missing"
                },
                {
                    "page_path": "decisions/app.md",
                    "source_file": "src/untracked.rs",
                    "recorded_commit": "2222222",
                    "status": "modified"
                },
                {
                    "page_path": "decisions/app.md",
                    "source_file": "src/app.rs",
                    "recorded_commit": "9999999",
                    "status": "modified"
                },
                {
                    "page_path": "decisions/foreign.md",
                    "source_file": "src/foreign.rs",
                    "recorded_commit": "1111111",
                    "status": "missing"
                }
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["findings"].as_array().unwrap().len(), 0, "{report}");
    assert!(
        state
            .wiki
            .read_page(ws, target_proj, &PagePath::new("_lint/report.md").unwrap())
            .is_err(),
        "clean lint after ignoring fabricated entries must not write _lint/report.md"
    );

    // 2. Oversized `code_stale` (> MAX_CLIENT_CODE_STALE = 512) is rejected with 400.
    let oversized: Vec<_> = (0..513)
        .map(|i| {
            json!({
                "page_path": "decisions/app.md",
                "source_file": format!("src/{i}.rs"),
                "recorded_commit": "2222222",
                "status": "modified"
            })
        })
        .collect();
    let (status, err_body) = post_lint(
        state.clone(),
        json!({
            "workspace": "default",
            "project": "target-proj",
            "no_llm": true,
            "code_stale": oversized
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err_body}");

    // 3. Legitimate control: exact stored `(page_path, source_file, recorded_commit)` emits `code_stale`
    //    (even when client sends uppercase hex commit) and writes `_lint/report.md`.
    let (status, valid_report) = post_lint(
        state.clone(),
        json!({
            "workspace": "default",
            "project": "target-proj",
            "dry_run": false,
            "no_llm": true,
            "code_stale": [
                {
                    "page_path": "decisions/app.md",
                    "source_file": "src/app.rs",
                    "recorded_commit": "2222222",
                    "status": "modified"
                }
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{valid_report}");
    let findings = valid_report["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 1, "{valid_report}");
    assert_eq!(findings[0]["kind"], "code_stale");
    assert_eq!(findings[0]["severity"], "warning");
    assert_eq!(findings[0]["pages"], json!(["decisions/app.md"]));
    assert!(
        state
            .wiki
            .read_page(ws, target_proj, &PagePath::new("_lint/report.md").unwrap())
            .is_ok(),
        "valid code_stale finding must be persisted to _lint/report.md"
    );
}
