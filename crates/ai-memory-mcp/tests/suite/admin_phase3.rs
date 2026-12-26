//! Integration tests for Phase 3 admin routes:
//! `POST /admin/reorg`, `POST /admin/lint`, `POST /admin/forget-sweep`,
//! `POST /admin/embed`, `POST /admin/commit`.
//!
//! Follows the same pattern as `admin_bootstrap.rs` and
//! `admin_status_search.rs`: build a real [`AdminState`] over a
//! tmpdir-backed store + wiki, drive the router with
//! `tower::ServiceExt::oneshot`.

use super::common::{get, post};
use ai_memory_core::{
    ActorContext, AgentKind, NewObservation, NewPage, NewSession, ObservationKind, PagePath,
    Sanitized, Sanitizer, SessionId, Tier,
};
use ai_memory_llm::SyntheticEmbedder;
use ai_memory_mcp::AdminState;
use ai_memory_store::{
    AutoImproveProposalOperation, AutoImproveProposalStatus, DecayParams, NewAutoImproveProposal,
    StageAutoImproveRun, Store,
};
use ai_memory_wiki::Wiki;
use ai_memory_wiki::WritePageRequest;
use axum::http::StatusCode;
use serde_json::json;
use std::sync::Arc;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a minimal `AdminState` with no LLM and no embedder.
async fn make_state(tmp: &TempDir) -> (AdminState, Store) {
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
    (state, store)
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

fn telemetry_stage_input(
    ws: ai_memory_core::WorkspaceId,
    proj: ai_memory_core::ProjectId,
) -> StageAutoImproveRun {
    StageAutoImproveRun {
        sanitizer: ai_memory_core::Sanitizer::builtin(),
        workspace_id: ws,
        project_id: proj,
        session_id: None,
        provider: Some("test".into()),
        model: Some("test-model".into()),
        summary: Some("test telemetry seed".into()),
        warnings_json: serde_json::json!([]),
        rejected_candidates_json: serde_json::json!([]),
        config_json: serde_json::json!({}),
        proposal_actor: ActorContext::default(),
        proposals: vec![NewAutoImproveProposal {
            operation: AutoImproveProposalOperation::Create,
            target_path: PagePath::new("notes/telemetry.md").unwrap(),
            kind: "note".into(),
            title: "Telemetry seed".into(),
            confidence: 0.9,
            rationale: "seed report telemetry".into(),
            evidence_json: serde_json::json!([]),
            body_markdown: "# Telemetry".into(),
            artifact_sha256: None,
            edit_mode: None,
            patch_json: None,
            expected_base_body_sha256: None,
        }],
    }
}

#[tokio::test]
async fn auto_improve_report_returns_telemetry_without_creating_proposals() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    store
        .writer
        .stage_auto_improve_run(telemetry_stage_input(ws, proj))
        .await
        .unwrap();
    let before = store
        .reader
        .list_auto_improve_proposals(ws, proj, None, 50)
        .await
        .unwrap()
        .len();

    let resp = post(
        state,
        "/admin/auto-improve/report",
        json!({ "workspace": "default", "project": "scratch", "since_days": 30, "limit": 3 }),
    )
    .await;
    let status = resp.status();
    let body = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(body["summary"].as_str().unwrap().contains("run(s)"));
    assert_eq!(body["aggregate"]["run_count"].as_u64().unwrap(), 1);
    assert_eq!(
        body["aggregate"]["proposals_by_status"][0]["key"]
            .as_str()
            .unwrap(),
        "pending"
    );
    assert_eq!(body["terminal_rates"]["denominator"].as_u64().unwrap(), 0);

    let after = store
        .reader
        .list_auto_improve_proposals(ws, proj, None, 50)
        .await
        .unwrap()
        .len();
    assert_eq!(after, before, "report endpoint must not stage proposals");
    let pending = store
        .reader
        .list_auto_improve_proposals(ws, proj, Some(AutoImproveProposalStatus::Pending), 50)
        .await
        .unwrap()
        .len();
    assert_eq!(pending, before);
}

#[tokio::test]
async fn auto_improve_report_missing_scope_fails_closed() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();

    let resp = post(
        state,
        "/admin/auto-improve/report",
        json!({ "workspace": "default", "project": "missing" }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn auto_improve_report_stage_creates_one_report_proposal_and_approval_writes_page() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();

    let before = store
        .reader
        .list_auto_improve_proposals(ws, proj, None, 50)
        .await
        .unwrap()
        .len();
    let resp = post(
        state.clone(),
        "/admin/auto-improve/report",
        json!({ "workspace": "default", "project": "scratch", "since_days": 30, "limit": 3, "stage": true }),
    )
    .await;
    let status = resp.status();
    let body = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let proposal_ids = body["proposal_ids"].as_array().unwrap();
    assert_eq!(proposal_ids.len(), 1);
    assert_eq!(body["sidecar_paths"].as_array().unwrap().len(), 1);

    let proposals = store
        .reader
        .list_auto_improve_proposals(ws, proj, None, 50)
        .await
        .unwrap();
    assert_eq!(proposals.len(), before + 1);
    let staged = proposals
        .iter()
        .find(|p| p.id.to_string() == proposal_ids[0].as_str().unwrap())
        .unwrap();
    assert_eq!(staged.status, AutoImproveProposalStatus::Pending);
    assert_eq!(staged.kind, "auto_improve_report");
    let target_path = staged.target_path.as_str().to_string();
    assert!(target_path.starts_with("notes/auto-improve-report-"));
    assert!(target_path.ends_with(".md"));
    assert!(
        store
            .reader
            .page_body_by_ids(ws, proj, &target_path)
            .await
            .unwrap()
            .is_none(),
        "staging must not write the target page before approval"
    );

    let approve_resp = post(
        state.clone(),
        &format!(
            "/admin/pending-writes/{}/approve?workspace=default&project=scratch",
            staged.id
        ),
        json!({}),
    )
    .await;
    assert_eq!(approve_resp.status(), StatusCode::OK);
    let report_page = store
        .reader
        .page_body_by_ids(ws, proj, &target_path)
        .await
        .unwrap()
        .expect("approval writes report page");
    assert!(report_page.body.contains("# Auto-Improve Telemetry Report"));
    assert_eq!(
        store
            .reader
            .list_auto_improve_proposals(ws, proj, None, 50)
            .await
            .unwrap()
            .len(),
        before + 1,
        "approval must not create extra proposals"
    );

    let telemetry_resp = post(
        state,
        "/admin/auto-improve/report",
        json!({ "workspace": "default", "project": "scratch", "since_days": 30, "limit": 10 }),
    )
    .await;
    assert_eq!(telemetry_resp.status(), StatusCode::OK);
    let telemetry = body_json(telemetry_resp).await;
    let maintenance = telemetry["aggregate"]["maintenance_proposals_by_kind"]
        .as_array()
        .unwrap();
    assert!(maintenance.iter().any(|row| {
        row["key"].as_str() == Some("auto_improve_report") && row["count"].as_u64() == Some(1)
    }));
    assert_eq!(
        telemetry["aggregate"]["proposals_by_kind"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "report proposals are maintenance, not learning proposals"
    );
}

// ---------------------------------------------------------------------------
// reorg
// ---------------------------------------------------------------------------

/// Seed two sessions in two distinct cwds inside the "scratch" project.
async fn seed_sessions_for_reorg(store: &Store) -> (SessionId, SessionId) {
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let scratch = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();

    let sid_a = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: sid_a,
            workspace_id: ws,
            project_id: scratch,
            agent_kind: AgentKind::ClaudeCode,
            cwd: Some(std::path::PathBuf::from("/home/user/alpha-repo")),
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    store
        .writer
        .insert_observation(Sanitized::new(
            NewObservation {
                occurred_at: None,
                session_id: sid_a,
                workspace_id: ws,
                project_id: scratch,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "alpha prompt".into(),
                body: "".into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
            &Sanitizer::builtin(),
        ))
        .await
        .unwrap();

    let sid_b = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: sid_b,
            workspace_id: ws,
            project_id: scratch,
            agent_kind: AgentKind::ClaudeCode,
            cwd: Some(std::path::PathBuf::from("/home/user/beta-repo")),
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    store
        .writer
        .insert_observation(Sanitized::new(
            NewObservation {
                occurred_at: None,
                session_id: sid_b,
                workspace_id: ws,
                project_id: scratch,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "beta prompt".into(),
                body: "".into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
            &Sanitizer::builtin(),
        ))
        .await
        .unwrap();

    (sid_a, sid_b)
}

#[tokio::test]
async fn reorg_dry_run_returns_plan_entries() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let (sid_a, sid_b) = seed_sessions_for_reorg(&store).await;

    let resp = post(state, "/admin/reorg", json!({ "dry_run": true })).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let body = body_json(resp).await;
    let plan = body["plan"].as_array().unwrap();
    // Both sessions are in the wrong (scratch) project; both must appear.
    assert_eq!(plan.len(), 2, "two sessions need moving: {body}");

    let session_ids: Vec<&str> = plan
        .iter()
        .map(|e| e["session_id"].as_str().unwrap())
        .collect();
    assert!(
        session_ids.contains(&sid_a.to_string().as_str())
            || session_ids.iter().any(|s| *s == sid_a.to_string()),
        "sid_a must be in plan"
    );
    assert!(
        session_ids.iter().any(|s| *s == sid_b.to_string()),
        "sid_b must be in plan"
    );

    // dry-run → summary counters must be zero.
    assert_eq!(body["summary"]["sessions_moved"].as_u64().unwrap(), 0);
    assert!(body["dry_run"].as_bool().unwrap());
}

/// A cwd named like a reserved scope stays where it is: the reorg neither
/// moves sessions into `_global` / a profile project nor creates one.
#[tokio::test]
async fn reorg_never_targets_a_reserved_scope() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let scratch = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    for dir in [
        "/home/user/_global",
        "/home/user/_profile",
        "/home/user/gamma-repo",
    ] {
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: SessionId::new(),
                workspace_id: ws,
                project_id: scratch,
                agent_kind: AgentKind::ClaudeCode,
                cwd: Some(std::path::PathBuf::from(dir)),
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
    }

    let resp = post(state, "/admin/reorg", json!({ "dry_run": false })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body["summary"]["sessions_moved"].as_u64().unwrap(),
        1,
        "only the ordinary cwd moves: {body}"
    );
    let scopes = store.reader.list_all_scopes().await.unwrap();
    assert!(
        scopes
            .iter()
            .all(|s| s.project_name != "_profile" && s.project_name != "_global"),
        "reorg must not create a reserved project: {scopes:?}"
    );
    assert!(scopes.iter().any(|s| s.project_name == "gamma-repo"));
}

#[tokio::test]
async fn reorg_live_moves_sessions() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    seed_sessions_for_reorg(&store).await;

    let resp = post(state, "/admin/reorg", json!({ "dry_run": false })).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let body = body_json(resp).await;
    assert_eq!(body["summary"]["sessions_moved"].as_u64().unwrap(), 2);
    assert_eq!(body["summary"]["observations_updated"].as_u64().unwrap(), 2);
    assert!(!body["dry_run"].as_bool().unwrap());
}

#[tokio::test]
async fn reorg_does_not_store_nongit_cwd_as_repo_path() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    seed_sessions_for_reorg(&store).await;

    let resp = post(state, "/admin/reorg", json!({ "dry_run": false })).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let scopes = store.reader.list_all_scopes().await.unwrap();
    for project_name in ["alpha-repo", "beta-repo"] {
        let scope = scopes
            .iter()
            .find(|s| s.workspace_name == "default" && s.project_name == project_name)
            .unwrap_or_else(|| panic!("missing reorg-created project {project_name}"));
        assert_eq!(
            scope.repo_path, None,
            "admin reorg must not turn non-git cwd into catch-all repo_path for {project_name}"
        );
    }
}

#[tokio::test]
async fn reorg_live_graveyards_only_default_workspace_pages() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    seed_sessions_for_reorg(&store).await;

    let default_ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let default_proj = store
        .writer
        .get_or_create_project(default_ws, "scratch", None)
        .await
        .unwrap();
    store
        .writer
        .upsert_page(NewPage {
            workspace_id: default_ws,
            project_id: default_proj,
            path: PagePath::new("notes/default-latest.md").unwrap(),
            title: "Default latest".into(),
            body: "default workspace page should be graveyarded".into(),
            tier: Tier::Semantic,
            frontmatter_json: serde_json::json!({}),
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

    let sibling_ws = store
        .writer
        .get_or_create_workspace("sibling")
        .await
        .unwrap();
    let sibling_proj = store
        .writer
        .get_or_create_project(sibling_ws, "scratch", None)
        .await
        .unwrap();
    store
        .writer
        .upsert_page(NewPage {
            workspace_id: sibling_ws,
            project_id: sibling_proj,
            path: PagePath::new("notes/sibling-latest.md").unwrap(),
            title: "Sibling latest".into(),
            body: "sibling workspace page must remain latest".into(),
            tier: Tier::Semantic,
            frontmatter_json: serde_json::json!({}),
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

    let resp = post(state, "/admin/reorg", json!({ "dry_run": false })).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let body = body_json(resp).await;
    assert_eq!(body["summary"]["pages_graveyarded"].as_u64().unwrap(), 1);

    let default_hits = store
        .reader
        .recent_pages_for_project(default_ws, default_proj, 10)
        .await
        .unwrap();
    assert!(
        default_hits.is_empty(),
        "default workspace latest page should be graveyarded"
    );

    let sibling_hits = store
        .reader
        .recent_pages_for_project(sibling_ws, sibling_proj, 10)
        .await
        .unwrap();
    assert_eq!(
        sibling_hits.len(),
        1,
        "sibling workspace latest page must survive default reorg"
    );
    assert_eq!(sibling_hits[0].path.as_str(), "notes/sibling-latest.md");
}

#[tokio::test]
async fn reorg_empty_store_returns_empty_plan() {
    let tmp = TempDir::new().unwrap();
    let (state, _store) = make_state(&tmp).await;

    let resp = post(state, "/admin/reorg", json!({})).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let body = body_json(resp).await;
    assert_eq!(body["plan"].as_array().unwrap().len(), 0);
}

// ---------------------------------------------------------------------------
// lint
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lint_dry_run_returns_lint_report_shape() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;

    // Seed a page so the lint pass has something to evaluate.
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    store
        .writer
        .upsert_page(NewPage {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new("notes/test.md").unwrap(),
            title: "Test page".into(),
            body: "Some content for lint testing.".into(),
            tier: Tier::Semantic,
            frontmatter_json: serde_json::json!({}),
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

    let resp = post(
        state,
        "/admin/lint",
        json!({
            "workspace": "default",
            "project": "scratch",
            "dry_run": true,
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let body = body_json(resp).await;
    // LintReport must have a `findings` array (possibly empty when
    // the rule-based pass finds nothing to flag).
    assert!(
        body["findings"].is_array(),
        "response must have a findings array: {body}"
    );
}

// ---------------------------------------------------------------------------
// forget-sweep
// ---------------------------------------------------------------------------

#[tokio::test]
async fn forget_sweep_dry_run_returns_sweep_report_shape() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();

    let resp = post(
        state,
        "/admin/forget-sweep",
        json!({
            "workspace": "default",
            "project": "scratch",
            "dry_run": true,
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let body = body_json(resp).await;
    // SweepReport must have `dry_run`, `candidates_evaluated`, `evicted`,
    // and `hard_deleted` fields.
    assert!(
        body["dry_run"].is_boolean(),
        "response must have dry_run field: {body}"
    );
    assert!(
        body["candidates_evaluated"].is_number(),
        "response must have candidates_evaluated: {body}"
    );
    assert!(
        body["evicted"].is_array(),
        "response must have evicted array: {body}"
    );
}

// ---------------------------------------------------------------------------
// embed
// ---------------------------------------------------------------------------

#[tokio::test]
async fn embed_without_embedder_returns_503() {
    let tmp = TempDir::new().unwrap();
    // AdminState is built with `embedder: None` by `make_state`.
    let (state, _store) = make_state(&tmp).await;

    let resp = post(
        state,
        "/admin/embed",
        json!({
            "workspace": "default",
            "project": "scratch",
            "reembed": false,
        }),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "embed without embedder must return 503"
    );

    let body = body_json(resp).await;
    assert!(
        body["error"].as_str().unwrap_or("").contains("embedder"),
        "error must mention embedder: {body}"
    );
}

#[tokio::test]
async fn embed_missing_project_scope_does_not_create_workspace() {
    let tmp = TempDir::new().unwrap();
    let (mut state, store) = make_state(&tmp).await;
    state.embedder = Some(Arc::new(SyntheticEmbedder::new(64)));

    let resp = post(
        state,
        "/admin/embed",
        json!({
            "workspace": "missing",
            "project": "ghost",
            "reembed": false,
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let missing_ws = store
        .reader
        .find_workspace("missing".to_string())
        .await
        .unwrap();
    assert!(
        missing_ws.is_none(),
        "embed must not create a missing workspace"
    );
}

/// An abstract-only repair is visible in the live report: `embedded` counts
/// body vectors, so without `abstracts_embedded` the run that wrote the
/// missing abstract vector reported no work at all (#3042).
#[tokio::test]
async fn embed_reports_an_abstract_only_repair() {
    let tmp = TempDir::new().unwrap();
    let (mut state, store) = make_state(&tmp).await;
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
    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: alpha,
            path: PagePath::new("notes/a.md").unwrap(),
            frontmatter: serde_json::json!({
                "title": "A",
                "tier": "semantic",
                "abstract": "one-line summary for the abstract stream",
            }),
            body: "alpha content".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("A".into()),
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
    state.embedder = Some(Arc::new(SyntheticEmbedder::new(64)));
    let embed = |dry_run: bool| {
        let state = state.clone();
        async move {
            let resp = post(
                state,
                "/admin/embed",
                json!({ "workspace": "default", "project": "alpha", "dry_run": dry_run }),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK);
            body_json(resp).await
        }
    };

    let first = embed(false).await;
    assert_eq!(first["embedded"], 1, "{first}");
    assert_eq!(first["abstracts_embedded"], 1, "{first}");

    // Keep the body vector, drop only the abstract vector.
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    let removed = conn
        .execute("DELETE FROM page_abstract_embeddings", [])
        .unwrap();
    assert_eq!(removed, 1);

    let preview = embed(true).await;
    assert_eq!(preview["would_embed"], 1, "{preview}");
    assert_eq!(preview["abstracts_embedded"], 0, "{preview}");

    let repair = embed(false).await;
    assert_eq!(repair["embedded"], 0, "body vector was current: {repair}");
    assert_eq!(repair["abstracts_embedded"], 1, "{repair}");
    assert_eq!(repair["failed"], 0, "{repair}");
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM page_abstract_embeddings", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(rows, 1);

    let repeat = embed(false).await;
    assert_eq!(repeat["skipped"], 1, "{repeat}");
    assert_eq!(repeat["abstracts_embedded"], 0, "{repeat}");
}

#[tokio::test]
async fn embed_all_projects_rebuilds_workspace_projects() {
    let tmp = TempDir::new().unwrap();
    let (mut state, store) = make_state(&tmp).await;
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
    let beta = store
        .writer
        .get_or_create_project(ws, "beta", None)
        .await
        .unwrap();

    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: alpha,
            path: PagePath::new("notes/a.md").unwrap(),
            frontmatter: serde_json::json!({"title": "A", "tier": "semantic"}),
            body: "alpha content".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("A".into()),
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: beta,
            path: PagePath::new("notes/b.md").unwrap(),
            frontmatter: serde_json::json!({"title": "B", "tier": "semantic"}),
            body: "beta content".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("B".into()),
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();

    state.embedder = Some(Arc::new(SyntheticEmbedder::new(64)));
    let resp = post(
        state,
        "/admin/embed",
        json!({
            "workspace": "default",
            "reembed": true,
            "all_projects": true,
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let body = body_json(resp).await;
    assert_eq!(body["embedded"].as_u64().unwrap(), 2, "{body}");
    assert_eq!(
        store
            .reader
            .embedded_page_ids(ws, alpha, "synthetic".into(), "bag-of-words-v1".into(), 64)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .reader
            .embedded_page_ids(ws, beta, "synthetic".into(), "bag-of-words-v1".into(), 64)
            .await
            .unwrap()
            .len(),
        1
    );
}

// ---------------------------------------------------------------------------
// commit
// ---------------------------------------------------------------------------

#[tokio::test]
async fn commit_clean_wiki_returns_not_committed() {
    let tmp = TempDir::new().unwrap();
    let (state, _store) = make_state(&tmp).await;

    let resp = post(state, "/admin/commit", json!({ "message": "test commit" })).await;
    // Route must not error; clean tree → committed: false.
    assert_eq!(resp.status(), StatusCode::OK);

    let body = body_json(resp).await;
    assert!(
        body["committed"].is_boolean(),
        "response must have committed field: {body}"
    );
    // An empty wiki may return either false (nothing to stage) or true
    // (first commit of an empty tree). Both are acceptable; we just
    // verify the route doesn't panic.
}

#[tokio::test]
async fn commit_with_new_page_returns_committed_true_and_40char_oid() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;

    // Write a page through the wiki so it lands on disk (git can see it).
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new("notes/commit-test.md").unwrap(),
            frontmatter: serde_json::json!({"title": "Commit test", "tier": "semantic"}),
            body: "Content for the commit test.".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("Commit test".into()),
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();

    let resp = post(state, "/admin/commit", json!({ "message": "test commit" })).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let body = body_json(resp).await;
    assert!(
        body["committed"].as_bool().unwrap_or(false),
        "expected committed=true after writing a page: {body}"
    );
    let oid = body["oid"].as_str().expect("oid field must be present");
    assert_eq!(oid.len(), 40, "oid must be a 40-char hex SHA: {oid}");
    assert!(
        oid.chars().all(|c| c.is_ascii_hexdigit()),
        "oid must be all hex digits: {oid}"
    );
}

#[tokio::test]
async fn checkpoints_list_and_restore_page_round_trip() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let path = PagePath::new("notes/recover.md").unwrap();

    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: path.clone(),
            frontmatter: serde_json::json!({"title": "Recover", "tier": "semantic"}),
            body: "old body".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("Recover".into()),
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
    let old_oid = state.wiki.commit_all("old checkpoint").unwrap().unwrap();

    let new_page_id = state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: path.clone(),
            frontmatter: serde_json::json!({"title": "Recover", "tier": "semantic"}),
            body: "new body".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("Recover".into()),
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
    state.wiki.commit_all("new checkpoint").unwrap().unwrap();

    let resp = get(state.clone(), "/admin/checkpoints?limit=5").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let checkpoints = body_json(resp).await;
    assert!(
        checkpoints
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["summary"] == "old checkpoint")),
        "expected old checkpoint in list: {checkpoints}"
    );

    let resp = post(
        state.clone(),
        "/admin/restore-page",
        json!({
            "workspace": "default",
            "project": "scratch",
            "path": "notes/recover.md",
            "rev": old_oid.to_string(),
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["path"], "notes/recover.md");
    assert_eq!(body["restored_from"], old_oid.to_string());

    let md = state.wiki.read_page(ws, proj, &path).unwrap();
    assert_eq!(md.body, "old body");
    let stored = store
        .reader
        .page_body_by_ids(ws, proj, "notes/recover.md")
        .await
        .unwrap()
        .expect("restored page should be indexed");
    assert_eq!(stored.body, "old body");

    let resp = post(
        state.clone(),
        "/admin/restore-page",
        json!({
            "workspace": "default",
            "project": "scratch",
            "path": "notes/recover.md",
            "page_id": new_page_id.to_string(),
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        state.wiki.read_page(ws, proj, &path).unwrap().body,
        "new body"
    );
    assert_eq!(
        store
            .reader
            .page_body_by_ids(ws, proj, path.as_str())
            .await
            .unwrap()
            .unwrap()
            .body,
        "new body"
    );
}

async fn check_restore_source_is_pinned_before_the_backup(source: &str) {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let path = PagePath::new("notes/recover.md").unwrap();
    let mut first_oid = None;
    for (index, body) in [
        "first checkpoint",
        "second checkpoint",
        "uncommitted content",
    ]
    .into_iter()
    .enumerate()
    {
        state
            .wiki
            .write_page(WritePageRequest {
                workspace_id: ws,
                project_id: proj,
                path: path.clone(),
                frontmatter: json!({"title": "Recover", "tier": "semantic"}),
                body: body.into(),
                tier: Tier::Semantic,
                pinned: false,
                title: Some("Recover".into()),
                admission_ctx: None,
                author_id: None,
                actor: ActorContext::anonymous(),
                evidence: Vec::new(),
                trust_class: None,
            })
            .await
            .unwrap();
        if index < 2 {
            let oid = state.wiki.commit_all(body).unwrap().unwrap();
            if index == 0 {
                first_oid = Some(oid.to_string());
            }
        }
    }
    let rev = if source == "oid" {
        first_oid.as_deref().unwrap()
    } else {
        source
    };
    let expected = if source == "HEAD" {
        "second checkpoint"
    } else {
        "first checkpoint"
    };
    let response = post(
        state.clone(),
        "/admin/restore-page",
        json!({
            "workspace": "default", "project": "scratch", "path": path.as_str(), "rev": rev,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = body_json(response).await;
    assert_eq!(response["restored_from"], rev);
    assert_eq!(
        state.wiki.read_page(ws, proj, &path).unwrap().body,
        expected,
        "the pre-restore checkpoint must not change what {rev} restores"
    );
    assert_eq!(
        store
            .reader
            .page_body_by_ids(ws, proj, path.as_str())
            .await
            .unwrap()
            .unwrap()
            .body,
        expected
    );
    let backup = response["pre_checkpoint"]
        .as_str()
        .expect("dirty tree is backed up");
    assert_eq!(
        state
            .wiki
            .page_at_checkpoint(ws, proj, &path, backup)
            .await
            .unwrap()
            .body,
        "uncommitted content"
    );
    assert!(
        response["checkpoint"].as_str().is_some(),
        "restored content is checkpointed"
    );
}

#[tokio::test]
async fn restore_page_pins_head_before_the_pre_restore_checkpoint() {
    check_restore_source_is_pinned_before_the_backup("HEAD").await;
}

#[tokio::test]
async fn restore_page_pins_relative_rev_before_the_pre_restore_checkpoint() {
    check_restore_source_is_pinned_before_the_backup("HEAD~1").await;
}

#[tokio::test]
async fn restore_page_full_oid_keeps_the_requested_checkpoint() {
    check_restore_source_is_pinned_before_the_backup("oid").await;
}

#[tokio::test]
async fn restore_page_from_an_unknown_rev_is_404_and_writes_no_checkpoint() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let write = |path: &str, body: &str| WritePageRequest {
        workspace_id: ws,
        project_id: proj,
        path: PagePath::new(path).unwrap(),
        frontmatter: serde_json::json!({"title": "Recover", "tier": "semantic"}),
        body: body.into(),
        tier: Tier::Semantic,
        pinned: false,
        title: Some("Recover".into()),
        admission_ctx: None,
        author_id: None,
        actor: ai_memory_core::ActorContext::anonymous(),
        evidence: Vec::new(),
        trust_class: None,
    };
    state
        .wiki
        .write_page(write("notes/recover.md", "old body"))
        .await
        .unwrap();
    let old_oid = state.wiki.commit_all("old checkpoint").unwrap().unwrap();
    state
        .wiki
        .write_page(write("notes/other.md", "uncommitted"))
        .await
        .unwrap();
    let commits = state.wiki.git().commit_count();

    for (path, rev) in [
        ("notes/recover.md", "0000000".to_owned()),
        ("notes/missing.md", old_oid.to_string()),
        ("notes/recover.md", "HEAD^{tree}".to_owned()),
        (
            "notes/recover.md",
            format!("HEAD:{ws}/{proj}/notes/recover.md"),
        ),
    ] {
        let resp = post(
            state.clone(),
            "/admin/restore-page",
            json!({"workspace": "default", "project": "scratch", "path": path, "rev": rev}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path} at {rev}");
    }
    assert_eq!(
        state.wiki.git().commit_count(),
        commits,
        "a refused restore must not write its pre-restore checkpoint"
    );

    let resp = post(
        state.clone(),
        "/admin/restore-page",
        json!({
            "workspace": "default",
            "project": "scratch",
            "path": "notes/recover.md",
            "rev": format!(" {old_oid} "),
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await["restored_from"], old_oid.to_string());
}

#[derive(Clone, Copy)]
enum SessionRestoreCase {
    PurgedSummary,
    PurgedLegacySummary,
    SurvivingManual,
    UnpurgedSummary,
}

async fn check_session_restore(source: &str, case: SessionRestoreCase) {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let sid = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: sid,
            workspace_id: ws,
            project_id: proj,
            agent_kind: AgentKind::ClaudeCode,
            cwd: None,
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    let path = PagePath::new(format!("sessions/{sid}.md")).unwrap();
    let mut historical = WritePageRequest {
        workspace_id: ws,
        project_id: proj,
        path: path.clone(),
        frontmatter: json!({"title": "Historical page"}),
        body: "historical body".into(),
        tier: Tier::Episodic,
        pinned: false,
        title: None,
        admission_ctx: None,
        author_id: None,
        actor: ActorContext::anonymous(),
        evidence: Vec::new(),
        trust_class: None,
    };
    if matches!(
        case,
        SessionRestoreCase::PurgedSummary | SessionRestoreCase::UnpurgedSummary
    ) {
        historical.frontmatter["session_id"] = json!(sid.to_string());
    }
    let mut version = state.wiki.write_page(historical.clone()).await.unwrap();
    let rev = state.wiki.commit_all("historical page").unwrap().unwrap();
    let mut summary = historical.clone();
    summary.frontmatter["session_id"] = json!(sid.to_string());
    summary.body = "current summary".into();
    let summary_id = state.wiki.write_page(summary).await.unwrap();
    store
        .writer
        .end_session(sid, Some(summary_id))
        .await
        .unwrap();
    if matches!(case, SessionRestoreCase::SurvivingManual) {
        let live_manual = state
            .wiki
            .write_page(WritePageRequest {
                body: "current manual replacement".into(),
                ..historical.clone()
            })
            .await
            .unwrap();
        if source == "page_id" {
            version = live_manual;
        }
    }
    let purged = !matches!(case, SessionRestoreCase::UnpurgedSummary);
    if purged {
        state
            .wiki
            .purge_session(ws, proj, sid, None, ai_memory_store::Compaction::Skip)
            .await
            .unwrap();
        assert!(
            state
                .wiki
                .purged_sessions(ws, proj)
                .await
                .unwrap()
                .contains(&sid)
        );
        assert!(
            store
                .reader
                .find_session_scope(sid)
                .await
                .unwrap()
                .is_none()
        );
    }
    let refused = matches!(
        case,
        SessionRestoreCase::PurgedSummary | SessionRestoreCase::PurgedLegacySummary
    );
    let abs = state.wiki.project_root(ws, proj).join(path.as_str());
    assert_eq!(abs.exists(), !refused);
    let before = store
        .reader
        .page_versions(ws, proj, path.to_string(), 10, 0)
        .await
        .unwrap()
        .total;
    if refused {
        // Legacy versions lack session_id and can survive as history (#701),
        // but there is no live manual replacement authorizing this restore.
        assert_eq!(
            before,
            u64::from(matches!(case, SessionRestoreCase::PurgedLegacySummary))
        );
    }
    let mut payload = json!({"workspace": "default", "project": "scratch", "path": path.as_str()});
    payload[source] = if source == "rev" {
        json!(rev.to_string())
    } else {
        json!(version.to_string())
    };
    let resp = post(state.clone(), "/admin/restore-page", payload).await;
    let status = resp.status();
    let body = body_json(resp).await;
    let after = store
        .reader
        .page_versions(ws, proj, path.to_string(), 10, 0)
        .await
        .unwrap()
        .total;
    let latest = store
        .reader
        .page_body_by_ids(ws, proj, path.as_str())
        .await
        .unwrap();
    if refused {
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "{source}: {body}; rows before={before}, after={after}, file exists={}",
            abs.exists()
        );
        assert_eq!(after, before, "a refused restore must not insert a version");
        assert!(
            latest.is_none(),
            "a refused restore must not revive the index"
        );
        assert!(
            !abs.exists(),
            "a refused restore must roll back the installed file"
        );
    } else {
        assert_eq!(status, StatusCode::OK, "{source}: {body}");
        let expected_body =
            if source == "page_id" && matches!(case, SessionRestoreCase::SurvivingManual) {
                "current manual replacement"
            } else {
                "historical body"
            };
        assert_eq!(latest.unwrap().body, expected_body);
        assert_eq!(
            state.wiki.read_page(ws, proj, &path).unwrap().body,
            expected_body
        );
    }
}

#[tokio::test]
async fn restore_purged_session_checkpoint_returns_conflict() {
    check_session_restore("rev", SessionRestoreCase::PurgedSummary).await;
}

#[tokio::test]
async fn restore_purged_legacy_session_checkpoint_returns_conflict() {
    check_session_restore("rev", SessionRestoreCase::PurgedLegacySummary).await;
}

#[tokio::test]
async fn restore_purged_legacy_or_older_manual_session_version_returns_conflict() {
    // A retained older manual version has the same unlinked frontmatter as
    // a legacy summary. Neither authorizes a restore without a live manual.
    check_session_restore("page_id", SessionRestoreCase::PurgedLegacySummary).await;
}

#[tokio::test]
async fn restore_surviving_manual_session_page_remains_allowed() {
    for source in ["rev", "page_id"] {
        check_session_restore(source, SessionRestoreCase::SurvivingManual).await;
    }
}

#[tokio::test]
async fn restore_unpurged_session_page_remains_allowed() {
    for source in ["rev", "page_id"] {
        check_session_restore(source, SessionRestoreCase::UnpurgedSummary).await;
    }
}
