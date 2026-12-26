//! A grant revoked while a request is in flight stops that request's write.
//!
//! Every write tool checks the caller's project access up front and then
//! sends the write as a separate writer command. A revocation is a writer
//! command too, so it can land between the two. These tests put it there
//! deterministically: a blocking admission webhook, which every one of these
//! tools awaits after its up-front check and before its write, revokes the
//! caller's grant and then admits the operation. The write must still be
//! refused, and a claim (message pop, handoff accept) must hand back nothing.
//! Each refusal has a control beside it: the same call with the grant left in
//! place succeeds, so a blanket deny cannot pass for the guard.

use ai_memory_consolidate::Consolidator;
use ai_memory_core::{
    ActorContext, AgentKind, ApiCredentialId, NewObservation, NewSession, NewUser, ObservationKind,
    ProjectId, Sanitized, Sanitizer, SessionId, UserId, UserRole, WorkspaceId,
};
use ai_memory_llm::{ChatRequest, ChatResponse, LlmProvider, LlmResult};
use ai_memory_mcp::AiMemoryServer;
use ai_memory_mcp::auth::{AuthState, require_bearer};
use ai_memory_store::{
    AccessMode, GrantLevel, Store, TokenPepper, WriterHandle, generate_api_key, hash_token,
};
use ai_memory_wiki::{AdmissionChain, AdmissionOp, FailurePolicy, WebhookConfig, Wiki};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tower::ServiceExt;

const ROOT_TOKEN: &str = "the-root-token";
const PEPPER: &str = "test-pepper-grant-revoked-mid-request-1234";

/// The grant the guard webhook revokes the next time it is called, if any.
type Armed = Arc<Mutex<Option<(UserId, ProjectId)>>>;

struct Harness {
    http: Router,
    store: Store,
    ws: WorkspaceId,
    secret: ProjectId,
    /// Revoked by the admission guard.
    armed: Armed,
    /// Revoked by the consolidation model, while it is being asked.
    model_armed: Armed,
    model_calls: Arc<AtomicUsize>,
    _tmp: TempDir,
}

/// A consolidation model that answers one fixed page, first revoking the
/// armed grant (once): the window in which a request waits for a model.
struct RevokingModel {
    writer: WriterHandle,
    armed: Armed,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl LlmProvider for RevokingModel {
    fn name(&self) -> &'static str {
        "revoking"
    }

    fn model(&self) -> &str {
        "revoking"
    }

    async fn complete(&self, _request: ChatRequest) -> LlmResult<ChatResponse> {
        unreachable!("consolidation only uses structured completion")
    }

    async fn complete_structured_raw(
        &self,
        _request: ChatRequest,
        _schema: Value,
    ) -> LlmResult<Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let target = self.armed.lock().unwrap().take();
        if let Some((user, project)) = target {
            self.writer
                .revoke_memory(user, project, None)
                .await
                .expect("revoke");
        }
        Ok(json!({
            "title": "Secret session",
            "body_markdown": "Compiled from the secret session.",
            "tags": [],
        }))
    }
}

/// A blocking guard that admits every operation, first revoking the armed
/// grant (once) through the server's own writer.
async fn revoking_guard(writer: WriterHandle, armed: Armed) -> std::net::SocketAddr {
    let app = Router::new().route(
        "/guard",
        axum::routing::post(move || {
            let writer = writer.clone();
            let armed = armed.clone();
            async move {
                let target = armed.lock().unwrap().take();
                if let Some((user, project)) = target {
                    writer
                        .revoke_memory(user, project, None)
                        .await
                        .expect("revoke");
                }
                StatusCode::NO_CONTENT
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

/// A multi-user server with a restricted `secret` project and the guard on
/// every operation these tests drive.
async fn harness() -> Harness {
    let tmp = TempDir::new().expect("tempdir");
    let store = Store::open(tmp.path()).expect("store");
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .expect("ws");
    let baked = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .expect("baked");
    let secret = store
        .writer
        .get_or_create_project(ws, "secret", None)
        .await
        .expect("secret");
    store
        .writer
        .set_access_mode(secret, AccessMode::Restricted)
        .await
        .expect("restrict secret");
    let armed: Armed = Arc::new(Mutex::new(None));
    let addr = revoking_guard(store.writer.clone(), armed.clone()).await;
    let chain = AdmissionChain::new(vec![WebhookConfig {
        name: "guard".into(),
        url: format!("http://{addr}/guard"),
        timeout_ms: 5_000,
        failure_policy: FailurePolicy::Reject,
        events: vec![
            AdmissionOp::WritePage,
            AdmissionOp::MessagePop,
            AdmissionOp::HandoffAccept,
            AdmissionOp::Consolidate,
        ],
        blocking: true,
        projects: Vec::new(),
        headers: Vec::new(),
    }])
    .expect("chain");
    let wiki = Wiki::new(tmp.path(), store.writer.clone())
        .expect("wiki")
        .with_store_reader(store.reader.clone())
        .with_admission_chain(chain);
    let model_armed: Armed = Arc::new(Mutex::new(None));
    let model_calls = Arc::new(AtomicUsize::new(0));
    let model: Arc<dyn LlmProvider> = Arc::new(RevokingModel {
        writer: store.writer.clone(),
        armed: model_armed.clone(),
        calls: model_calls.clone(),
    });
    let consolidator = Consolidator::new(
        store.reader.clone(),
        store.writer.clone(),
        wiki.clone(),
        model,
        ws,
        baked,
    );
    let server = AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, baked)
        .with_consolidator(wiki, Arc::new(consolidator));
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    let auth = AuthState::new(Some(ROOT_TOKEN.to_string()))
        .with_root_actor(ActorContext {
            user: Some("dj".to_string()),
            ..ActorContext::default()
        })
        .with_multiuser(
            TokenPepper::new(PEPPER),
            store.reader.clone(),
            store.writer.clone(),
        );
    let http =
        Router::new()
            .nest_service("/mcp", service)
            .layer(axum::middleware::from_fn_with_state(
                Arc::new(auth),
                require_bearer,
            ));
    Harness {
        http,
        store,
        ws,
        secret,
        armed,
        model_armed,
        model_calls,
        _tmp: tmp,
    }
}

/// A DB user holding a write grant on `secret`, and their bearer token.
async fn writer_on_secret(h: &Harness, username: &str) -> (UserId, String) {
    let token = generate_api_key().expect("token");
    let id = h
        .store
        .writer
        .create_human_user(
            NewUser {
                username: username.into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .expect("user");
    h.store
        .writer
        .create_api_credential(
            ApiCredentialId::new(),
            id,
            "test".into(),
            hash_token(&token, &TokenPepper::new(PEPPER)),
            None,
        )
        .await
        .expect("credential");
    h.store
        .writer
        .grant_memory(id, h.secret, GrantLevel::Write, None)
        .await
        .expect("grant");
    (id, token)
}

/// The tool's JSON payload, or the refusal text.
async fn call(
    router: &Router,
    bearer: &str,
    name: &str,
    arguments: Value,
) -> Result<Value, String> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    let req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("authorization", format!("Bearer {bearer}"))
        .body(Body::from(body.to_string()))
        .expect("mcp req");
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 4_000_000)
        .await
        .expect("body");
    let text = String::from_utf8(bytes.to_vec()).expect("utf8");
    if !status.is_success() {
        return Err(format!("HTTP {status}: {text}"));
    }
    let v: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("non-JSON: {text}: {e}"));
    if let Some(err) = v.get("error") {
        return Err(err.to_string());
    }
    let joined = v
        .pointer("/result/content")
        .and_then(|c| c.as_array())
        .unwrap_or_else(|| panic!("missing result.content: {text}"))
        .iter()
        .filter_map(|i| i.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    if v.pointer("/result/isError").and_then(Value::as_bool) == Some(true) {
        return Err(joined);
    }
    Ok(serde_json::from_str(&joined)
        .unwrap_or_else(|e| panic!("tool text not JSON: {joined}: {e}")))
}

/// The writer's refusal reaches the client as `invalid_params`, the code the
/// up-front check uses, not as a server fault.
fn assert_refusal(refused: &Result<Value, String>) {
    let text = refused
        .as_ref()
        .expect_err("a call whose grant was revoked mid-request must be refused");
    let error: Value =
        serde_json::from_str(text).unwrap_or_else(|e| panic!("not an MCP error: {text}: {e}"));
    assert_eq!(error["code"], -32602, "{error}");
}

fn in_secret(extra: Value) -> Value {
    let mut args = json!({ "workspace": "default", "project": "secret" });
    if let (Some(map), Value::Object(extra)) = (args.as_object_mut(), extra) {
        map.extend(extra);
    }
    args
}

fn arm(h: &Harness, user: UserId) {
    *h.armed.lock().unwrap() = Some((user, h.secret));
}

async fn root_reads(h: &Harness, path: &str) -> Option<String> {
    call(
        &h.http,
        ROOT_TOKEN,
        "memory_read_page",
        in_secret(json!({ "path": path })),
    )
    .await
    .ok()
    .and_then(|page| page["body"].as_str().map(str::to_owned))
}

#[tokio::test]
async fn a_page_write_is_refused_when_the_grant_is_revoked_mid_request() {
    let h = harness().await;
    let (alice, token) = writer_on_secret(&h, "alice").await;

    arm(&h, alice);
    let refused = call(
        &h.http,
        &token,
        "memory_write_page",
        in_secret(json!({ "path": "notes/late.md", "body": "# Late\n\nwritten after revoke" })),
    )
    .await;
    assert_refusal(&refused);
    assert_eq!(
        h.armed.lock().unwrap().take(),
        None,
        "the guard must have run, revoking the grant"
    );
    assert_eq!(
        root_reads(&h, "notes/late.md").await,
        None,
        "the refused write must leave no page"
    );
    let mut dirs = vec![h._tmp.path().to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            assert_ne!(
                path.file_name().and_then(|n| n.to_str()),
                Some("late.md"),
                "the refused write left its file on disk: {}",
                path.display()
            );
            if path.is_dir() {
                dirs.push(path);
            }
        }
    }
}

#[tokio::test]
async fn a_page_write_lands_when_the_grant_holds() {
    let h = harness().await;
    let (_alice, token) = writer_on_secret(&h, "alice").await;

    call(
        &h.http,
        &token,
        "memory_write_page",
        in_secret(json!({ "path": "notes/kept.md", "body": "# Kept\n\nstill granted" })),
    )
    .await
    .expect("a granted write lands");
    assert!(
        root_reads(&h, "notes/kept.md")
            .await
            .is_some_and(|body| body.contains("still granted"))
    );
}

/// Root queues mail for `secret`; it is pending until someone claims it.
async fn mail_for_secret(h: &Harness, body: &str) {
    call(
        &h.http,
        ROOT_TOKEN,
        "memory_message_send",
        json!({
            "from_workspace": "default",
            "from_project": "scratch",
            "to_workspace": "default",
            "to_project": "secret",
            "body": body,
        }),
    )
    .await
    .expect("root sends");
}

async fn pending_in_secret(h: &Harness) -> usize {
    let listed = call(
        &h.http,
        ROOT_TOKEN,
        "memory_message_list",
        in_secret(json!({})),
    )
    .await
    .expect("root lists");
    listed["messages"].as_array().map_or(0, |messages| {
        messages
            .iter()
            .filter(|m| m["state"].as_str() == Some("pending"))
            .count()
    })
}

#[tokio::test]
async fn a_message_pop_claims_nothing_when_the_grant_is_revoked_mid_request() {
    let h = harness().await;
    let (alice, token) = writer_on_secret(&h, "alice").await;
    mail_for_secret(&h, "the secret plan").await;
    assert_eq!(pending_in_secret(&h).await, 1);

    arm(&h, alice);
    let refused = call(&h.http, &token, "memory_message_pop", in_secret(json!({}))).await;
    assert_refusal(&refused);
    assert!(
        !format!("{refused:?}").contains("the secret plan"),
        "a refused pop must not carry the message: {refused:?}"
    );
    assert_eq!(
        h.armed.lock().unwrap().take(),
        None,
        "the guard must have run"
    );
    assert_eq!(
        pending_in_secret(&h).await,
        1,
        "the refused pop must leave the message pending"
    );
}

#[tokio::test]
async fn a_message_pop_claims_mail_when_the_grant_holds() {
    let h = harness().await;
    let (_alice, token) = writer_on_secret(&h, "alice").await;
    mail_for_secret(&h, "the secret plan").await;

    let popped = call(&h.http, &token, "memory_message_pop", in_secret(json!({})))
        .await
        .expect("a granted pop");
    assert_eq!(popped["message"]["body"].as_str(), Some("the secret plan"));
    assert_eq!(pending_in_secret(&h).await, 0);
}

/// Alice leaves a handoff in `secret` while her grant holds.
async fn handoff_by(h: &Harness, token: &str) -> String {
    let begun = call(
        &h.http,
        token,
        "memory_handoff_begin",
        in_secret(json!({ "summary": "the secret baton" })),
    )
    .await
    .expect("begin");
    begun["handoff_id"]
        .as_str()
        .unwrap_or_else(|| panic!("handoff id: {begun}"))
        .to_owned()
}

#[tokio::test]
async fn a_handoff_accept_claims_nothing_when_the_grant_is_revoked_mid_request() {
    let h = harness().await;
    let (alice, token) = writer_on_secret(&h, "alice").await;
    let id = handoff_by(&h, &token).await;

    arm(&h, alice);
    let refused = call(
        &h.http,
        &token,
        "memory_handoff_accept",
        in_secret(json!({ "handoff_id": id })),
    )
    .await;
    assert_refusal(&refused);
    assert!(
        !format!("{refused:?}").contains("the secret baton"),
        "a refused accept must not carry the handoff: {refused:?}"
    );
    assert_eq!(
        h.armed.lock().unwrap().take(),
        None,
        "the guard must have run"
    );

    // The baton is still open: re-granted, alice claims it now.
    h.store
        .writer
        .grant_memory(alice, h.secret, GrantLevel::Write, None)
        .await
        .expect("re-grant");
    let accepted = call(
        &h.http,
        &token,
        "memory_handoff_accept",
        in_secret(json!({ "handoff_id": id })),
    )
    .await
    .expect("accept after re-grant");
    assert_eq!(
        accepted["handoff"]["summary"].as_str(),
        Some("the secret baton")
    );
}

#[tokio::test]
async fn a_handoff_accept_claims_the_baton_when_the_grant_holds() {
    let h = harness().await;
    let (_alice, token) = writer_on_secret(&h, "alice").await;
    let id = handoff_by(&h, &token).await;

    let accepted = call(
        &h.http,
        &token,
        "memory_handoff_accept",
        in_secret(json!({ "handoff_id": id })),
    )
    .await
    .expect("a granted accept");
    assert_eq!(
        accepted["handoff"]["summary"].as_str(),
        Some("the secret baton")
    );
}

/// A completed session in `secret` with one observation to compile.
async fn secret_session(h: &Harness) -> SessionId {
    let session_id = SessionId::new();
    h.store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: session_id,
            workspace_id: h.ws,
            project_id: h.secret,
            agent_kind: AgentKind::Codex,
            cwd: None,
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .expect("session");
    h.store
        .writer
        .insert_observation(Sanitized::new(
            NewObservation {
                occurred_at: None,
                session_id,
                workspace_id: h.ws,
                project_id: h.secret,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "plan".into(),
                body: "the secret plan".into(),
                importance: 8,
                file_path: None,
                trust_class: None,
            },
            &Sanitizer::default(),
        ))
        .await
        .expect("observation");
    h.store
        .writer
        .end_session(session_id, None)
        .await
        .expect("end");
    session_id
}

async fn consolidate(h: &Harness, token: &str, session: SessionId) -> Result<Value, String> {
    call(
        &h.http,
        token,
        "memory_consolidate",
        json!({ "session_id": session.to_string() }),
    )
    .await
}

/// Revoked while admission is decided: the consolidation stops before it reads
/// the observations or asks the model, and writes nothing.
#[tokio::test]
async fn a_consolidation_stops_before_the_model_when_the_grant_is_revoked_at_admission() {
    let h = harness().await;
    let (alice, token) = writer_on_secret(&h, "alice").await;
    let session = secret_session(&h).await;

    arm(&h, alice);
    let refused = consolidate(&h, &token, session).await;
    assert_refusal(&refused);
    assert_eq!(
        h.armed.lock().unwrap().take(),
        None,
        "the guard must have run"
    );
    assert_eq!(
        h.model_calls.load(Ordering::SeqCst),
        0,
        "no model may be asked for a caller whose grant is gone"
    );
    assert_eq!(
        root_reads(&h, &format!("sessions/{session}.md")).await,
        None
    );
}

/// Revoked while the request waits on the model: the page is not written.
#[tokio::test]
async fn a_consolidation_writes_nothing_when_the_grant_is_revoked_during_the_model_call() {
    let h = harness().await;
    let (alice, token) = writer_on_secret(&h, "alice").await;
    let session = secret_session(&h).await;

    *h.model_armed.lock().unwrap() = Some((alice, h.secret));
    let refused = consolidate(&h, &token, session).await;
    assert_refusal(&refused);
    assert_eq!(
        h.model_calls.load(Ordering::SeqCst),
        1,
        "the model was asked"
    );
    assert_eq!(
        h.model_armed.lock().unwrap().take(),
        None,
        "the model must have revoked the grant"
    );
    assert_eq!(
        root_reads(&h, &format!("sessions/{session}.md")).await,
        None
    );
}

#[tokio::test]
async fn a_consolidation_writes_the_page_when_the_grant_holds() {
    let h = harness().await;
    let (_alice, token) = writer_on_secret(&h, "alice").await;
    let session = secret_session(&h).await;

    consolidate(&h, &token, session)
        .await
        .expect("a granted consolidation");
    assert!(
        root_reads(&h, &format!("sessions/{session}.md"))
            .await
            .is_some_and(|body| body.contains("Compiled from the secret session"))
    );
}
