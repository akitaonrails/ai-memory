//! The session-aware bridge's launch-directory fallback (#2005).
//!
//! Claude Code's `/resume` keeps the bridge's launch-time session id while the
//! hooks publish the active project under the resumed one, so the bridge's
//! keyed pointer lookup misses. The bridge sends its launch directory's scope
//! in two headers, and the server fills it into an unscoped call only on that
//! miss. These tests drive the real hook ingress and MCP HTTP service under
//! `per_actor` isolation and check that the fallback is strictly a fallback:
//! a pointer the hooks published wins, the filled scope is authorized like an
//! explicit one, and it never moves the pointer.

use std::sync::Arc;
use std::time::Duration;

use ai_memory_core::{
    ActiveProject, ActiveProjectMode, ActorContext, AuthorizedViewer, NewPage, NewUser, PagePath,
    ProjectId, Tier, UserId, WorkspaceId,
};
use ai_memory_hooks::{HookState, ProjectCacheStore, SubagentSessionSet, hook_router};
use ai_memory_mcp::AiMemoryServer;
use ai_memory_mcp::launch_scope::{
    FALLBACK_PROJECT_HEADER, FALLBACK_WORKSPACE_HEADER, encode_header_value,
};
use ai_memory_store::{AccessMode, GrantLevel, Store};
use ai_memory_wiki::Wiki;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

pub(super) struct Harness {
    router: Router,
    pub(super) store: Store,
    pub(super) workspace: WorkspaceId,
    pub(super) active: ActiveProject,
    pub(super) api: ProjectId,
    pub(super) web: ProjectId,
    alice: UserId,
    ingest: Arc<tokio::sync::Semaphore>,
    _tmp: TempDir,
}

async fn page(store: &Store, ws: WorkspaceId, project: ProjectId, body: &str) {
    store
        .writer
        .upsert_page(NewPage {
            workspace_id: ws,
            project_id: project,
            path: PagePath::new("notes/marker.md").unwrap(),
            title: "Marker".into(),
            body: body.into(),
            tier: Tier::Semantic,
            frontmatter_json: json!({}),
            pinned: false,
            links: vec![],
            author_id: None,
            expires_at: None,
            entities: vec![],
            evidence: vec![],
            trust_class: None,
        })
        .await
        .unwrap();
}

pub(super) async fn harness() -> Harness {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let baked = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let api = store
        .writer
        .get_or_create_project(ws, "acme-api", None)
        .await
        .unwrap();
    let web = store
        .writer
        .get_or_create_project(ws, "acme-web", None)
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
    page(&store, ws, api, "apievidence").await;
    page(&store, ws, web, "webevidence").await;
    page(&store, ws, secret, "secretevidence").await;
    let alice: UserId = store
        .writer
        .create_human_user(
            NewUser {
                username: "alice".into(),
                name: None,
                email: None,
            },
            ai_memory_core::UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();

    let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
    let active_project = ActiveProject::with_config(
        ActiveProjectMode::PerActor,
        Duration::from_secs(60),
        ai_memory_core::DEFAULT_MAX_ENTRIES,
    );
    let server = AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, baked)
        .with_wiki(wiki.clone())
        .with_active_project(active_project.clone());
    let mcp = StreamableHttpService::new(
        move || Ok(server.clone()),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    let ingest = Arc::new(tokio::sync::Semaphore::new(1));
    let hooks = hook_router(HookState {
        ingest_metrics: Arc::new(ai_memory_core::IngestMetrics::default()),
        workspace_id: ws,
        project_id: baked,
        writer: store.writer.clone(),
        reader: store.reader.clone(),
        wiki,
        consolidator: None,
        sanitizer: ai_memory_core::Sanitizer::default(),
        project_cache: Arc::new(tokio::sync::Mutex::new(ProjectCacheStore::default())),
        active_project: active_project.clone(),
        ingest_semaphore: ingest.clone(),
        ingest_gates: ai_memory_hooks::IngestGates::default(),
        session_agents: ai_memory_hooks::SessionAgents::default(),
        project_briefs: ai_memory_hooks::ProjectBriefs::default(),
        cwd_probes: ai_memory_hooks::CwdProbes::default(),
        consolidate_on_session_end: false,
        session_consolidation_notify: None,
        profile_notify: None,
        capture_assistant_enabled: false,
        assistant_excerpt_max_bytes: ai_memory_hooks::ASSISTANT_EXCERPT_MAX_BYTES,
        claim_handoff_on_session_start: true,
        deliver_handoff_on_session_start: true,
        deliver_recovery_on_session_start: true,
        create_handoff_on_session_end: true,
        per_user_slots: false,
        mid_session_routing: ai_memory_core::MidSessionRouting::default(),
        profile: ai_memory_core::profile::ProfileSettings::default(),
        ingest_drop_list: ai_memory_hooks::IngestDropList::default(),
        record_tool_names: false,
        skip_wiki_checkpoints: false,
        subagent_sessions: Arc::new(tokio::sync::Mutex::new(SubagentSessionSet::default())),
        ingest_rate: Arc::new(tokio::sync::Mutex::new(
            ai_memory_hooks::IngestRateLimiter::disabled(),
        )),
        home_dir: None,
        trusted_proxy_identity: false,
        index_file_paths: false,
    });
    // Every request is alice, a database user under per-repository
    // authorization, so the restricted project refuses her.
    let router =
        Router::new()
            .nest_service("/mcp", mcp)
            .merge(hooks)
            .layer(axum::middleware::from_fn(
                move |mut request: Request<Body>, next: axum::middleware::Next| async move {
                    request.extensions_mut().insert(alice);
                    request.extensions_mut().insert(AuthorizedViewer(alice));
                    request.extensions_mut().insert(ActorContext {
                        user: Some("alice".into()),
                        ..ActorContext::default()
                    });
                    next.run(request).await
                },
            ));
    Harness {
        router,
        store,
        workspace: ws,
        active: active_project,
        api,
        web,
        alice,
        ingest,
        _tmp: tmp,
    }
}

impl Harness {
    /// A Claude Code session start in `project`, as the hooks publish it.
    pub(super) async fn session_start(&self, session: &str, project: &str) {
        let body = json!({"event": "session-start", "session_id": session,
            "cwd": format!("/tmp/aim-2005/{project}")});
        let request = Request::builder()
            .method("POST")
            .uri(format!(
                "/hook?event=session-start&agent=claude-code&project={project}"
            ))
            .header("host", "localhost")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.ingest.available_permits() != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    /// One `tools/call` from a session-aware bridge with `session`, carrying
    /// the launch scope `fallback` when given. Returns the tool's text and
    /// whether it failed.
    async fn call(
        &self,
        session: &str,
        fallback: Option<(&str, &str)>,
        name: &str,
        arguments: Value,
    ) -> (String, bool) {
        self.call_with_meta(session, fallback, json!({}), name, arguments)
            .await
    }

    /// [`Self::call`] with the client's per-call `_meta`.
    pub(super) async fn call_with_meta(
        &self,
        session: &str,
        fallback: Option<(&str, &str)>,
        meta: Value,
        name: &str,
        arguments: Value,
    ) -> (String, bool) {
        let mut request = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream");
        if !session.is_empty() {
            request = request.header("x-memory-actor-session-id", session);
        }
        if let Some((workspace, project)) = fallback {
            request = request
                .header(FALLBACK_WORKSPACE_HEADER, encode_header_value(workspace))
                .header(FALLBACK_PROJECT_HEADER, encode_header_value(project));
        }
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments, "_meta": meta}});
        let response = self
            .router
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 4_000_000)
            .await
            .unwrap();
        let envelope: Value = serde_json::from_slice(&bytes).unwrap();
        if let Some(error) = envelope.get("error") {
            return (error.to_string(), true);
        }
        let text = envelope
            .pointer("/result/content")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        let failed = envelope.pointer("/result/isError") == Some(&json!(true));
        (text, failed)
    }

    async fn query(&self, session: &str, fallback: Option<(&str, &str)>, term: &str) -> String {
        let (text, failed) = self
            .call(session, fallback, "memory_query", json!({"query": term}))
            .await;
        assert!(!failed, "{text}");
        text
    }

    pub(super) async fn page_in(&self, project: ProjectId, path: &str) -> bool {
        self.store
            .reader
            .latest_page_id_by_ids(self.workspace, project, path.to_owned())
            .await
            .unwrap()
            .is_some()
    }
}

/// The reported case: a session whose id has no published pointer (the
/// bridge's launch-time id after `/resume`) reads and writes its launch
/// directory's project instead of the server default, and a session whose
/// pointer the hooks published keeps it even when the hint names another
/// project.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pointer_miss_falls_back_to_the_launch_scope_and_a_live_pointer_wins() {
    let h = harness().await;
    // The resumed session publishes; the bridge still sends the old id.
    h.session_start("resumed-session", "acme-api").await;

    // Control: without the hint the old id misses and lands in scratch,
    // and an unscoped write is refused as a mismatch.
    assert!(
        !h.query("launch-session", None, "apievidence")
            .await
            .contains("notes/marker.md")
    );
    let (refused, failed) = h
        .call(
            "launch-session",
            None,
            "memory_write_page",
            json!({"path": "notes/fallback.md", "body": "x"}),
        )
        .await;
    assert!(failed, "{refused}");
    assert!(!h.page_in(h.api, "notes/fallback.md").await);

    // With the hint the miss resolves to the launch directory's project.
    assert!(
        h.query(
            "launch-session",
            Some(("default", "acme-api")),
            "apievidence"
        )
        .await
        .contains("notes/marker.md")
    );
    let (written, failed) = h
        .call(
            "launch-session",
            Some(("default", "acme-api")),
            "memory_write_page",
            json!({"path": "notes/fallback.md", "body": "x"}),
        )
        .await;
    assert!(!failed, "{written}");
    assert!(h.page_in(h.api, "notes/fallback.md").await);

    // A published pointer wins over a hint naming another project: reads
    // and writes stay in acme-api.
    let text = h
        .query(
            "resumed-session",
            Some(("default", "acme-web")),
            "webevidence",
        )
        .await;
    assert!(!text.contains("notes/marker.md"), "{text}");
    let (_, failed) = h
        .call(
            "resumed-session",
            Some(("default", "acme-web")),
            "memory_write_page",
            json!({"path": "notes/pointer.md", "body": "x"}),
        )
        .await;
    assert!(!failed);
    assert!(h.page_in(h.api, "notes/pointer.md").await);
    assert!(!h.page_in(h.web, "notes/pointer.md").await);

    // A scope the call names itself is kept as it is.
    assert!(
        h.query_named("launch-session", "acme-web", "webevidence")
            .await
            .contains("notes/marker.md")
    );

    // The hint never moved the pointer: the old id still misses without it.
    assert!(
        !h.query("launch-session", None, "apievidence")
            .await
            .contains("notes/marker.md")
    );
}

impl Harness {
    async fn query_named(&self, session: &str, project: &str, term: &str) -> String {
        let (text, failed) = self
            .call(
                session,
                Some(("default", "acme-api")),
                "memory_query",
                json!({"query": term, "workspace": "default", "project": project}),
            )
            .await;
        assert!(!failed, "{text}");
        text
    }
}

/// The hint is authorized like an explicit scope, because it becomes one: a
/// restricted project the caller has no grant on is refused rather than
/// read, and a hint naming a project that does not exist creates nothing on
/// a read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_launch_scope_never_reaches_a_project_the_caller_cannot_read() {
    let h = harness().await;
    h.session_start("other-session", "acme-api").await;

    let (text, failed) = h
        .call(
            "launch-session",
            Some(("default", "secret")),
            "memory_query",
            json!({"query": "secretevidence"}),
        )
        .await;
    assert!(failed, "the restricted project must refuse: {text}");
    assert!(!text.contains("notes/marker.md"), "{text}");

    let (text, failed) = h
        .call(
            "launch-session",
            Some(("default", "ghost")),
            "memory_query",
            json!({"query": "anything"}),
        )
        .await;
    assert!(failed, "{text}");
    assert!(
        h.store
            .reader
            .find_project(h.workspace, "ghost".into())
            .await
            .unwrap()
            .is_none()
    );
}

/// A static client sends no lifecycle session ID. Two sessions of that client
/// have published different projects, so the actor's latest pointer names the
/// remote checkout while the page arguments name the locally known one (#2705).
#[tokio::test]
async fn page_writes_use_the_callers_checkout_before_the_active_project() {
    let h = harness().await;
    let checkout = "/work/alpha";
    let alpha = h
        .store
        .writer
        .get_or_create_project(h.workspace, "alpha", Some(checkout.into()))
        .await
        .unwrap();
    let other_ws = h
        .store
        .writer
        .get_or_create_workspace("remote")
        .await
        .unwrap();
    let remote = h
        .store
        .writer
        .get_or_create_project(other_ws, "remote", None)
        .await
        .unwrap();
    for (session, ws, project) in [
        ("session-a", h.workspace, alpha),
        ("session-b", other_ws, remote),
    ] {
        let actor = ai_memory_core::ActorKey {
            user: Some("user:alice".into()),
            session_id: Some(session.into()),
        };
        h.active.set_for(&actor, ws, project, false);
    }
    let write = |tool: &'static str, mut target: Value, path: String| {
        let h = &h;
        async move {
            let page = json!({"path": path, "body": "# Hello", "create_only": true});
            if tool == "memory_write_pages_batch" {
                target["pages"] = json!([page]);
            } else {
                target
                    .as_object_mut()
                    .unwrap()
                    .extend(page.as_object().unwrap().clone());
            }
            h.call("", None, tool, target).await
        }
    };

    for tool in ["memory_write_page", "memory_write_pages_batch"] {
        for (case, target, ws, project) in [
            (
                "checkout",
                json!({"cwd": "/work/alpha/src"}),
                h.workspace,
                alpha,
            ),
            (
                "explicit",
                json!({"cwd": checkout, "workspace": "default", "project": "acme-api"}),
                h.workspace,
                h.api,
            ),
        ] {
            let path = format!("notes/{case}-{tool}.md");
            let (text, failed) = write(tool, target, path.clone()).await;
            assert!(!failed, "{text}");
            assert!(
                h.store
                    .reader
                    .latest_page_id_by_ids(ws, project, path)
                    .await
                    .unwrap()
                    .is_some(),
                "{case}: {tool}"
            );
        }
    }
    // The single-page tool keeps #2680's pointer fallback for an unmatched
    // cwd; the batch tool refuses it (covered by the next test).
    let (text, failed) = write(
        "memory_write_page",
        json!({"cwd": "/client/remote"}),
        "notes/remote-memory_write_page.md".into(),
    )
    .await;
    assert!(!failed, "{text}");
    assert!(
        h.store
            .reader
            .latest_page_id_by_ids(other_ws, remote, "notes/remote-memory_write_page.md".into())
            .await
            .unwrap()
            .is_some()
    );
    for target in [
        json!({}),
        json!({"cwd": " "}),
        json!({"cwd": checkout, "workspace": "default"}),
        json!({"cwd": checkout, "project": "acme-api"}),
        json!({"cwd": checkout, "project_id": h.api.to_string()}),
    ] {
        let (text, failed) = write(
            "memory_write_pages_batch",
            target,
            "notes/incomplete.md".into(),
        )
        .await;
        assert!(failed, "{text}");
    }
    let other = h
        .store
        .writer
        .get_or_create_project(other_ws, "shared", Some(checkout.into()))
        .await
        .unwrap();
    for tool in ["memory_write_page", "memory_write_pages_batch"] {
        let path = format!("notes/ambiguous-{tool}.md");
        let (text, failed) = write(tool, json!({"cwd": checkout}), path.clone()).await;
        assert!(
            failed && text.contains("Pass an explicit workspace and project"),
            "{text}"
        );
        for (ws, project) in [(h.workspace, alpha), (other_ws, other), (other_ws, remote)] {
            assert!(
                h.store
                    .reader
                    .latest_page_id_by_ids(ws, project, path.clone())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }
}

/// A `cwd` is only a way to name a destination, never a grant (#2705). Alice,
/// a database user, points both page-write tools at a directory inside a
/// restricted checkout: without a grant, and with only a read grant, the call
/// is refused and nothing lands there or falls back to another project. The
/// control grants her write and the same calls succeed in that project.
#[tokio::test]
async fn a_checkout_cwd_never_writes_into_a_project_the_caller_cannot_write() {
    let h = harness().await;
    let vault = h
        .store
        .writer
        .get_or_create_project(h.workspace, "vault", Some("/work/vault".into()))
        .await
        .unwrap();
    h.store
        .writer
        .set_access_mode(vault, AccessMode::Restricted)
        .await
        .unwrap();
    let scratch = h
        .store
        .reader
        .find_project(h.workspace, "scratch".into())
        .await
        .unwrap()
        .expect("the baked project exists");
    let write = |tool: &'static str, path: String| {
        let h = &h;
        async move {
            let page = json!({"path": path, "body": "# Vault", "create_only": true});
            let mut target = json!({"cwd": "/work/vault/src"});
            if tool == "memory_write_pages_batch" {
                target["pages"] = json!([page]);
            } else {
                target
                    .as_object_mut()
                    .unwrap()
                    .extend(page.as_object().unwrap().clone());
            }
            h.call("", None, tool, target).await
        }
    };
    let tools = ["memory_write_page", "memory_write_pages_batch"];

    for (grant, label) in [(None, "no grant"), (Some(GrantLevel::Read), "read grant")] {
        if let Some(level) = grant {
            h.store
                .writer
                .grant_memory(h.alice, vault, level, None)
                .await
                .unwrap();
        }
        for tool in tools {
            let path = format!("notes/refused-{tool}.md");
            let (text, failed) = write(tool, path.clone()).await;
            assert!(failed, "{label}: {tool} wrote through a cwd: {text}");
            for project in [vault, scratch, h.api, h.web] {
                assert!(
                    !h.page_in(project, &path).await,
                    "{label}: {tool} left a page behind"
                );
            }
        }
    }

    h.store
        .writer
        .grant_memory(h.alice, vault, GrantLevel::Write, None)
        .await
        .unwrap();
    for tool in tools {
        let path = format!("notes/granted-{tool}.md");
        let (text, failed) = write(tool, path.clone()).await;
        assert!(!failed, "write grant: {tool}: {text}");
        assert!(h.page_in(vault, &path).await, "write grant: {tool}");
        assert!(!h.page_in(scratch, &path).await, "write grant: {tool}");
    }
}

/// A bulk import never lands in the active-project pointer (#2705): the
/// pointer may be stale, and before `cwd` support an unscoped batch was
/// refused. Only a cwd inside one registered checkout stands in for the
/// destination; an unmatched or missing cwd is refused and writes nothing.
#[tokio::test]
async fn a_batch_without_a_matching_checkout_never_falls_back_to_the_active_project() {
    let h = harness().await;
    let alpha = h
        .store
        .writer
        .get_or_create_project(h.workspace, "alpha", Some("/work/alpha".into()))
        .await
        .unwrap();
    let scratch = h
        .store
        .reader
        .find_project(h.workspace, "scratch".into())
        .await
        .unwrap()
        .expect("the baked project exists");
    // A static client's pointer, as a stale earlier session left it.
    h.active.set_for(
        &ai_memory_core::ActorKey {
            user: Some("user:alice".into()),
            session_id: Some("stale-session".into()),
        },
        h.workspace,
        h.web,
        false,
    );
    let batch = |mut target: Value, path: &str| {
        let h = &h;
        target["pages"] = json!([{"path": path, "body": "# Import", "create_only": true}]);
        async move { h.call("", None, "memory_write_pages_batch", target).await }
    };

    for (case, target) in [
        ("unmatched cwd", json!({"cwd": "/client/elsewhere"})),
        ("no cwd", json!({})),
    ] {
        let (text, failed) = batch(target, "notes/import.md").await;
        assert!(
            failed,
            "{case}: the batch wrote without a destination: {text}"
        );
        for project in [alpha, scratch, h.api, h.web] {
            assert!(
                !h.page_in(project, "notes/import.md").await,
                "{case}: a page landed in a project nobody named"
            );
        }
    }

    let (text, failed) = batch(json!({"cwd": "/work/alpha/src"}), "notes/import.md").await;
    assert!(!failed, "{text}");
    assert!(h.page_in(alpha, "notes/import.md").await);
    assert!(!h.page_in(h.web, "notes/import.md").await);
}
