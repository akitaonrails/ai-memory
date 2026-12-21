//! `/api/v1` JSON for the dashboard data that only HTML showed (#3022).
//!
//! Adversarial: each route keeps its `/web` counterpart's gate. A restricted
//! project is refused to a viewer without a grant, another operator's session
//! reads as not found, a session from another project is not found here, the
//! workstream overview stays root-only once operators are distinguished, and
//! pending counts never name a project the viewer cannot read. Each refusal
//! has a legitimate control beside it.

use ai_memory_core::{
    ActorContext, AgentKind, AuthLevel, AuthorizedViewer, NewSession, NewUser, PagePath, ProjectId,
    SessionId, Tier, TokenCall, UserId, UserRole, WorkspaceId,
};
use ai_memory_store::{
    AccessMode, GrantLevel, NewRetrievalHistory, NewRetrievalHistoryHit, PrepareWorkstreamRun,
    Store, WorkstreamSelection,
};
use ai_memory_web::{api_router, router};
use ai_memory_wiki::{Wiki, WritePageRequest};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

struct Fixture {
    _tmp: TempDir,
    store: Store,
    wiki: Wiki,
    ws: WorkspaceId,
    app: ProjectId,
    alice: UserId,
    alice_session: SessionId,
    bob_session: SessionId,
}

async fn user(store: &Store, name: &str) -> UserId {
    store
        .writer
        .create_human_user(
            NewUser {
                username: name.into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap()
}

async fn session(
    store: &Store,
    ws: WorkspaceId,
    project: ProjectId,
    owner: &str,
    input_tokens: u64,
) -> SessionId {
    let sid = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            id: sid,
            workspace_id: ws,
            project_id: project,
            agent_kind: AgentKind::Codex,
            cwd: None,
            actor_user: Some(ai_memory_core::IdentityKey::User(owner.into()).storage_key()),
            occurred_at: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    store
        .writer
        .upsert_token_calls(
            sid,
            vec![TokenCall {
                context: None,
                call_id: format!("call-{owner}"),
                input_tokens,
                output_tokens: 5,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                model: None,
            }],
        )
        .await
        .unwrap();
    store
        .writer
        .record_retrieval_history(
            NewRetrievalHistory {
                workspace_id: ws,
                project_id: project,
                session_id: sid,
                query: format!("{owner} private query"),
                scope_kind: "project".into(),
                source: "fts,entity".into(),
                result_limit: Some(10),
                min_relevance: None,
                filters: None,
                duration_us: 4200,
                result_count: 1,
                notice: None,
                hits: vec![NewRetrievalHistoryHit {
                    page_path: "notes/rotation.md".into(),
                    page_version: None,
                    relevance: Some(0.5),
                    explanation: None,
                }],
            },
            100,
        )
        .await
        .unwrap();
    sid
}

fn page(ws: WorkspaceId, project: ProjectId, path: &str, body: &str) -> WritePageRequest {
    WritePageRequest {
        workspace_id: ws,
        project_id: project,
        path: PagePath::new(path).unwrap(),
        frontmatter: json!({"kind": "fact"}),
        body: body.to_owned(),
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

/// `team/app` and `team/other` are open; `team/secret` is restricted and
/// alice holds no grant on it. Alice and bob each own one `app` session.
async fn fixture() -> Fixture {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
    let ws = store.writer.get_or_create_workspace("team").await.unwrap();
    let app = store
        .writer
        .get_or_create_project(ws, "app", None)
        .await
        .unwrap();
    store
        .writer
        .get_or_create_project(ws, "other", None)
        .await
        .unwrap();
    let secret = store
        .writer
        .get_or_create_project(ws, "secret", None)
        .await
        .unwrap();
    store
        .writer
        .set_access_mode(secret, AccessMode::Restricted)
        .await
        .unwrap();
    let alice = user(&store, "alice").await;
    user(&store, "bob").await;
    let alice_session = session(&store, ws, app, "alice", 100).await;
    let bob_session = session(&store, ws, app, "bob", 900).await;
    session(&store, ws, secret, "alice", 50).await;
    wiki.write_page(page(
        ws,
        app,
        "notes/rotation.md",
        "# Token rotation\n\nRotate the signing token weekly.",
    ))
    .await
    .unwrap();
    wiki.write_page(page(
        ws,
        secret,
        "notes/secret-rotation.md",
        "# Secret rotation\n\nSECRET-ONLY-MARKER token rotation.",
    ))
    .await
    .unwrap();
    Fixture {
        _tmp: tmp,
        store,
        wiki,
        ws,
        app,
        alice,
        alice_session,
        bob_session,
    }
}

fn as_alice(f: &Fixture, uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .extension(AuthLevel::User)
        .extension(AuthorizedViewer(f.alice))
        .extension(ActorContext {
            user: Some("alice".into()),
            ..ActorContext::anonymous()
        })
        .body(Body::empty())
        .unwrap()
}

fn as_level(uri: &str, level: AuthLevel) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .extension(level)
        .extension(ActorContext {
            user: Some("admin".into()),
            ..ActorContext::anonymous()
        })
        .body(Body::empty())
        .unwrap()
}

async fn call(f: &Fixture, request: Request<Body>) -> (StatusCode, Value) {
    let response = api_router(f.store.reader.clone(), f.wiki.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    if status == StatusCode::OK {
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );
    }
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn dashboard_api_usage_is_scoped_to_project_session_and_owner() {
    let f = fixture().await;
    let project = "/workspaces/team/projects/app/usage";

    // Alice sees her own response, not bob's; root sees both.
    let (status, mine) = call(&f, as_alice(&f, project)).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["call_count"], 1, "{mine}");
    assert_eq!(mine["input"], 100, "{mine}");
    assert_eq!(mine["calls"][0]["session_id"], f.alice_session.to_string());
    assert_eq!(mine["page_size"], 50);
    let (_, all) = call(&f, as_level(project, AuthLevel::Root)).await;
    assert_eq!(all["call_count"], 2, "{all}");
    assert_eq!(all["input"], 1000, "{all}");

    // Bob's session is not found for alice, found for root.
    let bob_usage = format!(
        "/workspaces/team/projects/app/sessions/{}/usage",
        f.bob_session
    );
    let (status, body) = call(&f, as_alice(&f, &bob_usage)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.to_string().contains("call-bob"), "{body}");
    let (status, body) = call(&f, as_level(&bob_usage, AuthLevel::Root)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["calls"][0]["call_id"], "call-bob", "{body}");
    assert_eq!(body["session_id"], f.bob_session.to_string());

    // Her own session is readable; the same id under another project is not.
    let own = format!(
        "/workspaces/team/projects/app/sessions/{}/usage",
        f.alice_session
    );
    let (status, body) = call(&f, as_alice(&f, &own)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["call_count"], 1, "{body}");
    let elsewhere = format!(
        "/workspaces/team/projects/other/sessions/{}/usage",
        f.alice_session
    );
    assert_eq!(
        call(&f, as_alice(&f, &elsewhere)).await.0,
        StatusCode::NOT_FOUND
    );

    // A restricted project without a grant is refused; a granted one is not.
    let secret = "/workspaces/team/projects/secret/usage";
    let (status, body) = call(&f, as_alice(&f, secret)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.get("call_count").is_none(), "{body}");
    let secret_id = f
        .store
        .reader
        .find_project(f.ws, "secret".into())
        .await
        .unwrap()
        .unwrap();
    f.store
        .writer
        .grant_memory(f.alice, secret_id, GrantLevel::Read, None)
        .await
        .unwrap();
    assert_eq!(call(&f, as_alice(&f, secret)).await.0, StatusCode::OK);

    // An unknown project is not found and not created; a bad filter is 400.
    assert_eq!(
        call(&f, as_alice(&f, "/workspaces/team/projects/ghost/usage"))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert!(
        f.store
            .reader
            .find_project(f.ws, "ghost".into())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        call(&f, as_alice(&f, &format!("{project}?calls_sort=bogus")))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let _ = f.app;
}

#[tokio::test]
async fn dashboard_api_retrievals_keep_the_session_visibility_gate() {
    let f = fixture().await;
    let path = |project: &str, sid: SessionId| {
        format!("/workspaces/team/projects/{project}/sessions/{sid}/retrievals")
    };

    let (status, body) = call(&f, as_alice(&f, &path("app", f.alice_session))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["records"][0]["query"], "alice private query");
    assert_eq!(
        body["records"][0]["hits"][0]["page_path"],
        "notes/rotation.md"
    );

    let (status, body) = call(&f, as_alice(&f, &path("app", f.bob_session))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.to_string().contains("bob private query"), "{body}");
    let (status, body) = call(&f, as_level(&path("app", f.bob_session), AuthLevel::Root)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["records"][0]["query"], "bob private query");

    assert_eq!(
        call(&f, as_alice(&f, &path("other", f.alice_session)))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&f, as_alice(&f, &path("secret", f.alice_session)))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &f,
            as_alice(&f, "/workspaces/team/projects/app/sessions/nope/retrievals")
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn dashboard_api_search_explain_follows_the_search_scope_rules() {
    let f = fixture().await;

    let (status, body) = call(
        &f,
        as_alice(
            &f,
            "/search/explain?q=token%20rotation&workspace=team&project=app",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let hits = body["hits"].as_array().unwrap();
    assert!(!hits.is_empty(), "{body}");
    assert!(hits.iter().all(|hit| hit["project"] == "app"), "{body}");
    assert!(hits[0]["explain"].is_object(), "{body}");
    assert!(
        body["streams_active"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == "fts"),
        "{body}"
    );
    assert!(body["timings"]["fts_ms"].is_number(), "{body}");

    // The restricted project is refused, with or without a term.
    for uri in [
        "/search/explain?q=token&workspace=team&project=secret",
        "/search/explain?workspace=team&project=secret",
    ] {
        let (status, body) = call(&f, as_alice(&f, uri)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
        assert!(!body.to_string().contains("SECRET-ONLY-MARKER"), "{body}");
    }

    // A cross-project search covers only readable projects; root's covers all.
    let (status, body) = call(&f, as_alice(&f, "/search/explain?q=rotation")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.to_string().contains("secret"), "{body}");
    assert_eq!(body["streams_active"], json!(["fts"]), "{body}");
    let (_, body) = call(&f, as_level("/search/explain?q=rotation", AuthLevel::Root)).await;
    assert!(body.to_string().contains("secret-rotation"), "{body}");

    // The plain search keeps its bare-array shape and carries no trace.
    let (status, body) = call(
        &f,
        as_alice(&f, "/search?q=token%20rotation&workspace=team&project=app"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.is_array(), "{body}");
    assert!(body[0].get("explain").is_none(), "{body}");
}

async fn prepare(store: &Store, project: &str) {
    let workspace_id = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let project_id = store
        .writer
        .get_or_create_project(workspace_id, project, None)
        .await
        .unwrap();
    store
        .writer
        .prepare_workstream_run(PrepareWorkstreamRun {
            scope_by_id: false,
            workspace_id,
            project_id,
            repo_fingerprint: "repo-secret".into(),
            worktree_fingerprint: "tree-secret".into(),
            cwd: "/secret/checkout".into(),
            agent: AgentKind::Codex,
            automatic_harness: false,
            available_agents: Vec::new(),
            selection: WorkstreamSelection::New("live stream".into()),
            lease_owner: "lease-secret".into(),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn dashboard_api_workstreams_are_root_only_once_operators_are_distinguished() {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
    prepare(&store, "solo").await;
    let get = |level: AuthLevel| {
        let api = api_router(store.reader.clone(), wiki.clone());
        async move {
            let response = api.oneshot(as_level("/workstreams", level)).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, String::from_utf8(bytes.to_vec()).unwrap())
        }
    };

    // A single-operator install is admitted, as `/web/workstreams` is.
    let (status, body) = get(AuthLevel::Anonymous).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["workstreams"][0]["name"], "live stream", "{body}");
    assert_eq!(value["workstreams"][0]["status"], "active", "{body}");
    assert_eq!(value["workstreams"][0]["project"], "solo", "{body}");
    assert_eq!(value["has_next"], false);
    for secret in ["/secret/", "repo-secret", "tree-secret", "lease-secret"] {
        assert!(!body.contains(secret), "leaked {secret}: {body}");
    }

    user(&store, "alice").await;
    let (status, body) = get(AuthLevel::Anonymous).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert!(!body.contains("live stream"), "{body}");
    let (status, body) = get(AuthLevel::User).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!body.contains("live stream"), "{body}");
    let (status, body) = get(AuthLevel::Root).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("live stream"), "{body}");
}

#[tokio::test]
async fn dashboard_api_pending_counts_list_every_readable_project_only() {
    let f = fixture().await;
    let web = router(f.store.reader.clone(), f.wiki.clone());
    let mut targets: Vec<String> = (0..6).map(|n| format!("mail-{n}")).collect();
    targets.push("secret".into());
    for name in &targets {
        let pid = f
            .store
            .writer
            .get_or_create_project(f.ws, name, None)
            .await
            .unwrap();
        // A recipient harness must have worked in the project.
        session(&f.store, f.ws, pid, "carol", 1).await;
        let message = json!({
            "from_workspace": "team", "from_project": "app",
            "to_workspace": "team", "to_project": name, "to_agent": "codex",
            "subject": "SUBJECT-TEXT", "body": "BODY-TEXT",
        });
        let response = web
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/messages")
                    .header("content-type", "application/json")
                    .header("x-ai-memory-ui", "1")
                    .extension(AuthLevel::Root)
                    .body(Body::from(message.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED, "{name}");
    }

    // Root sees every project, past the navigation badge's five.
    let (status, root) = call(&f, as_level("/inbox/pending-counts", AuthLevel::Root)).await;
    assert_eq!(status, StatusCode::OK, "{root}");
    assert_eq!(root["pending"], 7, "{root}");
    assert_eq!(root["project_count"], 7, "{root}");
    assert_eq!(root["projects"].as_array().unwrap().len(), 7, "{root}");
    assert!(root.to_string().contains("\"secret\""), "{root}");
    assert!(
        !root.to_string().contains("TEXT"),
        "message text leaked: {root}"
    );

    // Alice cannot read the restricted project, so it is not counted for her.
    let (status, mine) = call(&f, as_alice(&f, "/inbox/pending-counts")).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["pending"], 6, "{mine}");
    assert_eq!(mine["project_count"], 6, "{mine}");
    assert!(!mine.to_string().contains("\"secret\""), "{mine}");
}
