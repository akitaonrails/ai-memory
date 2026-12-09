//! Who a request names, and what that means for a handoff's owner.
//!
//! Two independent decisions have to agree or a baton lands somewhere its
//! author cannot reach:
//!
//! 1. **Which field names the human.** The auth middleware resolves a proxy
//!    that asserts a complete OIDC issuer/subject pair to `AuthLevel::User` —
//!    it named somebody. If ownership keys on `actor.user` alone, that request is
//!    "nobody" when a row is stamped, so every operator behind such a proxy
//!    writes into the one shared bucket and reads each other's prompt trails.
//! 2. **Whether the deployment tells operators apart at all.** A server with
//!    `[auth].bearer_token` + `[auth].root_username`, no `users` rows and no
//!    proxy has exactly one operator, but two transports: HTTP requests carry
//!    that one name, while the local stdio / in-process transport carries no
//!    actor. Stamping the name splits one person in half — what they write
//!    over HTTP becomes invisible to their own local CLI on the same data
//!    directory.
//!
//! These drive the real tools through the production JSON-RPC transport with
//! the production `require_bearer` middleware in front, so the rungs under test
//! are the ones an operator actually configures.

use ai_memory_core::ActorContext;
use ai_memory_mcp::AiMemoryServer;
use ai_memory_mcp::auth::{AuthState, require_bearer};
use ai_memory_store::Store;
use ai_memory_wiki::Wiki;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Value, json};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

const ROOT_TOKEN: &str = "the-root-token";
const PROXY_TOKEN: &str = "the-proxy-token";

struct Harness {
    /// The HTTP transport: production `require_bearer` in front of `/mcp`.
    http: Router,
    /// The stdio / in-process transport, modelled as the SAME server mounted
    /// with no auth layer at all — a call therefore carries neither an
    /// `ActorContext` nor an `AuthLevel`, which is exactly what a local
    /// `ai-memory` process or an editor's stdio MCP client produces.
    local: Router,
    store: Store,
    ws: ai_memory_core::WorkspaceId,
    proj: ai_memory_core::ProjectId,
    _tmp: TempDir,
}

fn mount(server: AiMemoryServer) -> Router {
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    Router::new().nest_service("/mcp", service)
}

/// `root_username` is `[auth].root_username`; `proxy` is
/// `[auth].actor_proxy_bearer_token`, which is also what makes the deployment
/// distinguish operators without ever writing a `users` row.
async fn harness(root_username: Option<&str>, proxy: bool) -> Harness {
    let tmp = TempDir::new().expect("tempdir");
    let store = Store::open(tmp.path()).expect("store");
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .expect("ws");
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .expect("proj");
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).expect("wiki");

    let server = AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, proj)
        .with_wiki(wiki)
        .with_trusted_proxy_identity(proxy);

    let mut auth_state = AuthState::new(Some(ROOT_TOKEN.to_string()));
    if let Some(user) = root_username {
        auth_state = auth_state.with_root_actor(ActorContext {
            user: Some(user.to_string()),
            ..ActorContext::default()
        });
    }
    if proxy {
        auth_state = auth_state.with_trusted_proxy_bearer(PROXY_TOKEN);
    }
    let http = mount(server.clone()).layer(axum::middleware::from_fn_with_state(
        Arc::new(auth_state),
        require_bearer,
    ));

    Harness {
        http,
        local: mount(server),
        store,
        ws,
        proj,
        _tmp: tmp,
    }
}

async fn call(router: &Router, name: &str, arguments: Value, headers: &[(&str, &str)]) -> Value {
    let v = call_raw(router, name, arguments, headers).await;
    if let Some(err) = v.get("error") {
        panic!("JSON-RPC error: {err}\nfull: {v}");
    }
    let joined = v
        .pointer("/result/content")
        .and_then(|c| c.as_array())
        .unwrap_or_else(|| panic!("missing result.content: {v}"))
        .iter()
        .filter_map(|i| i.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_str(&joined).unwrap_or_else(|e| panic!("tool text not JSON: {joined}: {e}"))
}

/// The whole JSON-RPC response to one tool call, an `error` member included.
async fn call_raw(
    router: &Router,
    name: &str,
    arguments: Value,
    headers: &[(&str, &str)],
) -> Value {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    let mut req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = router
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).expect("mcp req"))
        .await
        .expect("oneshot");
    let bytes = axum::body::to_bytes(resp.into_body(), 4_000_000)
        .await
        .expect("body");
    let text = String::from_utf8(bytes.to_vec()).expect("utf8");
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("non-JSON: {text}: {e}"))
}

fn root_headers() -> Vec<(&'static str, &'static str)> {
    vec![("authorization", "Bearer the-root-token")]
}

fn proxied(header: &'static str, value: &'static str) -> Vec<(&'static str, &'static str)> {
    let mut headers = vec![("authorization", "Bearer the-proxy-token"), (header, value)];
    if header == "x-memory-actor-sub" {
        headers.push(("x-memory-actor-issuer", "https://idp.example"));
    }
    headers
}

async fn begin(router: &Router, summary: &str, headers: &[(&str, &str)]) {
    let begun = call(
        router,
        "memory_handoff_begin",
        json!({ "workspace": "default", "project": "scratch", "summary": summary }),
        headers,
    )
    .await;
    assert!(
        begun.get("handoff_id").is_some(),
        "handoff not created: {begun}"
    );
}

/// The accepted handoff's summary, or `None` when the caller was shown nothing.
async fn accept(router: &Router, headers: &[(&str, &str)]) -> Option<String> {
    let got = call(
        router,
        "memory_handoff_accept",
        json!({ "workspace": "default", "project": "scratch" }),
        headers,
    )
    .await;
    got.pointer("/handoff/summary")
        .and_then(|s| s.as_str())
        .map(str::to_owned)
}

/// A single-operator server that happens to name its operator: one person, one
/// data directory, two transports. What the HTTP side writes must stay visible
/// to the local one, because there is nobody else it could belong to.
#[tokio::test]
async fn single_operator_handoff_crosses_between_http_and_local_transports() {
    let h = harness(Some("dj"), false).await;

    begin(&h.http, "the-http-baton", &root_headers()).await;

    assert_eq!(
        accept(&h.local, &[]).await.as_deref(),
        Some("the-http-baton"),
        "the operator's own local transport cannot see what they wrote over HTTP",
    );
}

/// …and the row itself carries no owner, so it is shared exactly as it was
/// before ownership existed. Pins the stamp, not just the read that follows it.
#[tokio::test]
async fn single_operator_handoff_is_stamped_shared() {
    let h = harness(Some("dj"), false).await;

    begin(&h.http, "the-http-baton", &root_headers()).await;

    let rows = h
        .store
        .reader
        .list_handoffs(h.ws, h.proj, None, ai_memory_core::OwnerFilter::Any, 10)
        .await
        .expect("list");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].origin.owner_user, None,
        "a deployment that separates nobody must stamp nobody",
    );
}

/// An ingress that terminates OIDC and forwards the stable issuer/subject pair
/// names a human. Ownership has to retain both parts or proxied operators can
/// share a bucket and read batons synthesised from a colleague's prompts.
#[tokio::test]
async fn oidc_proxy_operators_do_not_share_a_bucket() {
    let h = harness(Some("dj"), true).await;

    begin(
        &h.http,
        "alices-baton",
        &proxied("x-memory-actor-sub", "oidc-subject-alice"),
    )
    .await;

    assert_eq!(
        accept(&h.http, &proxied("x-memory-actor-sub", "oidc-subject-bob")).await,
        None,
        "a second proxied operator consumed a baton asserted for somebody else",
    );
    assert_eq!(
        accept(
            &h.http,
            &proxied("x-memory-actor-sub", "oidc-subject-alice")
        )
        .await
        .as_deref(),
        Some("alices-baton"),
        "the operator who created the baton must still be able to claim it",
    );
}

/// The named-user rung of the same rule, unchanged: two operators a deployment
/// really does tell apart stay isolated from each other.
#[tokio::test]
async fn named_proxy_operators_stay_isolated() {
    let h = harness(Some("dj"), true).await;

    begin(
        &h.http,
        "alices-baton",
        &proxied("x-memory-actor-user", "alice"),
    )
    .await;

    assert_eq!(
        accept(&h.http, &proxied("x-memory-actor-user", "bob")).await,
        None,
        "bob claimed alice's baton",
    );
    assert_eq!(
        accept(&h.http, &proxied("x-memory-actor-user", "alice"))
            .await
            .as_deref(),
        Some("alices-baton"),
    );
}

/// Absent = shared. A handoff with no owner — every row written before
/// ownership existed, and everything an unattributed caller writes — stays
/// visible to every reader in every mode, named or not.
#[tokio::test]
async fn legacy_unowned_handoffs_stay_visible_to_everyone() {
    let h = harness(Some("dj"), true).await;
    for i in 0..3 {
        h.store
            .writer
            .insert_handoff(ai_memory_core::NewHandoff {
                workspace_id: h.ws,
                project_id: h.proj,
                from_session_id: None,
                from_agent: ai_memory_core::AgentKind::ClaudeCode,
                to_agent: None,
                cwd: None,
                summary: format!("legacy-baton-{i}"),
                open_questions: Vec::new(),
                next_steps: Vec::new(),
                files_touched: Vec::new(),
                owner_user: None,
            })
            .await
            .expect("insert legacy handoff");
    }

    for (label, headers) in [
        ("named proxy user", proxied("x-memory-actor-user", "alice")),
        (
            "OIDC proxy user",
            proxied("x-memory-actor-sub", "oidc-subject-bob"),
        ),
        ("root with no assertion", root_headers()),
    ] {
        assert!(
            accept(&h.http, &headers)
                .await
                .is_some_and(|s| s.starts_with("legacy-baton-")),
            "{label} was refused a handoff that belongs to nobody",
        );
    }
}

/// `memory_handoff_accept`'s `status`, checked against the body: a handoff
/// comes back exactly when the status says this call claimed one.
async fn accept_status(router: &Router, headers: &[(&str, &str)]) -> String {
    let got = call(
        router,
        "memory_handoff_accept",
        json!({ "workspace": "default", "project": "scratch" }),
        headers,
    )
    .await;
    let status = got
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no status in {got}"))
        .to_owned();
    assert_eq!(
        got.get("handoff").is_some_and(|h| !h.is_null()),
        status == "claimed",
        "the body and the status disagree: {got}",
    );
    status
}

fn with_session(
    mut headers: Vec<(&'static str, &'static str)>,
    session: &'static str,
) -> Vec<(&'static str, &'static str)> {
    headers.push(("x-memory-actor-session-id", session));
    headers
}

/// `consumed_by_hook` tells an agent the baton is already in its context, so it
/// is said only to the session whose SessionStart claimed it. The session id on
/// the request is routing data a client can forge: a colleague forwarding that
/// id, the same operator from another session, and a request with no session
/// at all must each hear `none_pending`, not a pointer at someone else's context.
#[tokio::test]
async fn consumed_by_hook_is_reported_only_to_the_session_that_claimed_it() {
    use ai_memory_core::{AgentKind, HandoffAcceptance, NewSession, OwnerFilter, SessionId};

    let h = harness(Some("dj"), true).await;
    let alice = proxied("x-memory-actor-user", "alice");
    assert_eq!(accept_status(&h.http, &alice).await, "none_pending");

    begin(&h.http, "alices-baton", &alice).await;
    let rows = h
        .store
        .reader
        .list_handoffs(h.ws, h.proj, None, OwnerFilter::Any, 10)
        .await
        .expect("list");
    let owner = rows[0]
        .origin
        .owner_user
        .clone()
        .expect("a proxied operator owns the baton");

    // What the SessionStart hook does: claim the baton for Alice's session under
    // the native id her session-aware client then forwards on every MCP call.
    let session = SessionId::from_native("alice-claude-session");
    h.store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: session,
            workspace_id: h.ws,
            project_id: h.proj,
            agent_kind: AgentKind::ClaudeCode,
            cwd: None,
            actor_user: Some(owner.clone()),
            origin: None,
            lineage: None,
        })
        .await
        .expect("receiving session");
    let claimed = h
        .store
        .writer
        .accept_handoff(HandoffAcceptance {
            handoff_id: rows[0].scope.id,
            workspace_id: h.ws,
            project_id: h.proj,
            accepting_agent: AgentKind::ClaudeCode,
            accepting_session: Some(session),
            accepting_user: Some(owner.clone()),
            owner_filter: OwnerFilter::User(owner),
            receiving_cwd: None,
        })
        .await
        .expect("session-start claim");
    assert!(claimed);

    assert_eq!(
        accept_status(
            &h.http,
            &with_session(alice.clone(), "alice-claude-session")
        )
        .await,
        "consumed_by_hook",
        "the session that received the baton must be told it is in its context",
    );
    for (label, headers) in [
        (
            "bob forwarding alice's session id",
            with_session(
                proxied("x-memory-actor-user", "bob"),
                "alice-claude-session",
            ),
        ),
        (
            "alice from another session",
            with_session(alice.clone(), "alice-other-session"),
        ),
        ("alice with no session id", alice.clone()),
    ] {
        assert_eq!(
            accept_status(&h.http, &headers).await,
            "none_pending",
            "{label} was pointed at a handoff that is not in its context",
        );
    }

    // A baton left after the session started is still claimed normally.
    begin(&h.http, "a-later-baton", &alice).await;
    assert_eq!(
        accept_status(&h.http, &with_session(alice, "alice-claude-session")).await,
        "claimed",
    );
}

/// Open handoffs by summary, read straight from the store.
async fn handoffs_by_summary(
    h: &Harness,
) -> std::collections::HashMap<String, ai_memory_core::Handoff> {
    h.store
        .reader
        .list_handoffs(h.ws, h.proj, None, ai_memory_core::OwnerFilter::Any, 50)
        .await
        .expect("list")
        .into_iter()
        .map(|handoff| (handoff.content.summary.clone(), handoff))
        .collect()
}

/// Begin a live Claude Code session under `native` for `owner` in `proj`.
async fn claude_session(
    h: &Harness,
    proj: ai_memory_core::ProjectId,
    native: &str,
    owner: &str,
) -> ai_memory_core::SessionId {
    let id = ai_memory_core::SessionId::from_native(native);
    h.store
        .writer
        .begin_session(ai_memory_core::NewSession {
            occurred_at: None,
            id,
            workspace_id: h.ws,
            project_id: proj,
            agent_kind: ai_memory_core::AgentKind::ClaudeCode,
            cwd: Some("/repo".into()),
            actor_user: Some(owner.to_owned()),
            origin: None,
            lineage: None,
        })
        .await
        .expect("session");
    id
}

/// #2014: a handoff begun through the session-aware bridge records the
/// caller's session, harness and cwd, as `memory_message_send` does. The
/// session id is a header the caller controls, so it counts only for a session
/// recorded in the handoff's own project under the caller's owner filter: a
/// colleague forwarding Alice's id, and Alice naming her session in another
/// project, get an unattributed handoff and cannot retire the batons of the
/// session they named.
#[tokio::test]
async fn handoff_begin_records_only_the_callers_own_session() {
    use ai_memory_core::{AgentKind, NewHandoff};

    let h = harness(Some("dj"), true).await;
    let alice = proxied("x-memory-actor-user", "alice");
    let bob = proxied("x-memory-actor-user", "bob");
    begin(&h.http, "static-client", &alice).await;
    let owner = handoffs_by_summary(&h).await["static-client"]
        .origin
        .owner_user
        .clone()
        .expect("a proxied operator owns the baton");
    let other_proj = h
        .store
        .writer
        .get_or_create_project(h.ws, "other", None)
        .await
        .expect("other project");
    let session = claude_session(&h, h.proj, "alice-claude", &owner).await;
    claude_session(&h, other_proj, "alice-elsewhere", &owner).await;
    let checkpoint = h
        .store
        .writer
        .checkpoint_session_handoff(NewHandoff {
            workspace_id: h.ws,
            project_id: h.proj,
            from_session_id: Some(session),
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: Some("/repo".into()),
            summary: "turn-checkpoint".into(),
            open_questions: Vec::new(),
            next_steps: Vec::new(),
            files_touched: Vec::new(),
            owner_user: Some(owner.clone()),
        })
        .await
        .expect("checkpoint")
        .expect("a live session publishes its baton");

    begin(
        &h.http,
        "bob-forwarding-alices-session",
        &with_session(bob, "alice-claude"),
    )
    .await;
    begin(
        &h.http,
        "alice-naming-another-project",
        &with_session(alice.clone(), "alice-elsewhere"),
    )
    .await;
    let rows = handoffs_by_summary(&h).await;
    for label in [
        "static-client",
        "bob-forwarding-alices-session",
        "alice-naming-another-project",
    ] {
        let origin = &rows[label].origin;
        assert_eq!(origin.from_session_id, None, "{label} borrowed a session");
        assert_eq!(origin.from_agent, AgentKind::Other, "{label}");
        assert_eq!(origin.cwd, None, "{label}");
    }
    assert_eq!(
        rows["turn-checkpoint"].lifecycle.state,
        ai_memory_core::HandoffState::Open,
        "a foreign caller retired the named session's baton",
    );

    begin(&h.http, "alices-own", &with_session(alice, "alice-claude")).await;
    let rows = handoffs_by_summary(&h).await;
    let own = &rows["alices-own"].origin;
    assert_eq!(own.from_session_id, Some(session));
    assert_eq!(own.from_agent, AgentKind::ClaudeCode);
    assert_eq!(own.cwd.as_deref(), Some("/repo"));
    let replaced = rows
        .values()
        .find(|handoff| handoff.scope.id == checkpoint)
        .expect("checkpoint row");
    assert_eq!(
        replaced.lifecycle.state,
        ai_memory_core::HandoffState::Expired,
        "the explicit handoff supersedes its own session's automatic baton",
    );
}

/// #2014: `memory_handoff_accept` returns the row as the claim left it, with
/// the claiming harness taken from the caller's own session. A colleague
/// forwarding that session id is recorded as `other`, and a second accept
/// still finds nothing to claim.
#[tokio::test]
async fn handoff_accept_returns_the_claimed_row() {
    let h = harness(Some("dj"), true).await;
    let alice = proxied("x-memory-actor-user", "alice");
    begin(&h.http, "alices-baton", &alice).await;
    let owner = handoffs_by_summary(&h).await["alices-baton"]
        .origin
        .owner_user
        .clone()
        .expect("owner");
    claude_session(&h, h.proj, "alice-claude", &owner).await;

    let got = call(
        &h.http,
        "memory_handoff_accept",
        json!({ "workspace": "default", "project": "scratch" }),
        &with_session(alice.clone(), "alice-claude"),
    )
    .await;
    assert_eq!(got["status"], "claimed", "{got}");
    assert_eq!(got["handoff"]["summary"], "alices-baton");
    assert_eq!(got["handoff"]["state"], "accepted", "{got}");
    assert_eq!(got["handoff"]["accepted_by"], "claude-code", "{got}");
    assert_eq!(got["handoff"]["accepted_by_user"], owner.as_str(), "{got}");
    assert!(got["handoff"]["accepted_at"].is_string(), "{got}");
    assert_eq!(
        accept_status(&h.http, &with_session(alice.clone(), "alice-claude")).await,
        "none_pending",
        "a claimed handoff is claimed exactly once",
    );

    call(
        &h.http,
        "memory_handoff_begin",
        json!({
            "workspace": "default",
            "project": "scratch",
            "summary": "shared-baton",
            "shared": true,
        }),
        &alice,
    )
    .await;
    let got = call(
        &h.http,
        "memory_handoff_accept",
        json!({ "workspace": "default", "project": "scratch" }),
        &with_session(proxied("x-memory-actor-user", "bob"), "alice-claude"),
    )
    .await;
    assert_eq!(got["handoff"]["summary"], "shared-baton", "{got}");
    assert!(
        got["receipt"].is_null(),
        "foreign session cannot create a receipt"
    );
    assert_eq!(got["handoff"]["state"], "accepted", "{got}");
    assert_eq!(
        got["handoff"]["accepted_by"], "other",
        "bob borrowed alice's harness: {got}"
    );
}

/// An explicitly blank `handoff_id` names no baton. Read as omitted, it
/// claimed the latest eligible one, which may be the baton a parallel harness
/// was told to accept, and a claim cannot be undone. It is refused instead and
/// both batons stay open. A valid id with surrounding whitespace still claims
/// exactly its row, and omitting the id still claims the latest.
#[tokio::test]
async fn a_blank_handoff_id_claims_no_baton() {
    let h = harness(None, false).await;
    let root = root_headers();
    let mut ids = Vec::new();
    for summary in ["older-baton", "newer-baton"] {
        let begun = call(
            &h.http,
            "memory_handoff_begin",
            json!({ "workspace": "default", "project": "scratch", "summary": summary }),
            &root,
        )
        .await;
        ids.push(begun["handoff_id"].as_str().expect("handoff_id").to_owned());
    }
    let state = |rows: &std::collections::HashMap<String, ai_memory_core::Handoff>,
                 summary: &str| rows[summary].lifecycle.state;

    for blank in ["", " \t\n "] {
        let refused = call_raw(
            &h.http,
            "memory_handoff_accept",
            json!({ "workspace": "default", "project": "scratch", "handoff_id": blank }),
            &root,
        )
        .await;
        assert_eq!(refused["error"]["code"], -32602, "{refused}");
        assert!(
            refused["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("invalid handoff_id")),
            "{refused}"
        );
        let rows = handoffs_by_summary(&h).await;
        for summary in ["older-baton", "newer-baton"] {
            assert_eq!(
                state(&rows, summary),
                ai_memory_core::HandoffState::Open,
                "a blank handoff_id {blank:?} claimed {summary}",
            );
        }
    }

    let claimed = call(
        &h.http,
        "memory_handoff_accept",
        json!({
            "workspace": "default",
            "project": "scratch",
            "handoff_id": format!(" {}\n", ids[0]),
        }),
        &root,
    )
    .await;
    assert_eq!(claimed["status"], "claimed", "{claimed}");
    assert_eq!(claimed["handoff"]["summary"], "older-baton", "{claimed}");
    let rows = handoffs_by_summary(&h).await;
    assert_eq!(
        state(&rows, "newer-baton"),
        ai_memory_core::HandoffState::Open,
        "naming the older baton must leave the newer one open",
    );

    let latest = call(
        &h.http,
        "memory_handoff_accept",
        json!({ "workspace": "default", "project": "scratch" }),
        &root,
    )
    .await;
    assert_eq!(latest["status"], "claimed", "{latest}");
    assert_eq!(latest["handoff"]["summary"], "newer-baton", "{latest}");
}

/// A routing header is not receipt provenance, even for a registered session.
/// The proxy-authenticated extension is the positive control, and every read
/// remains scoped/owner-filtered after the session-only resolver runs.
#[tokio::test]
async fn handoff_receipts_require_trusted_session_and_resolve_only_registered_scope() {
    use ai_memory_core::{AgentKind, NewSession, SessionId};
    let h = harness(None, true).await;
    let native = "receipt-native-session";
    let session = SessionId::from_native(native);
    h.store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: session,
            workspace_id: h.ws,
            project_id: h.proj,
            agent_kind: AgentKind::Codex,
            cwd: None,
            actor_user: Some("user:alice".into()),
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    let mut alice = proxied("x-memory-actor-user", "alice");
    alice.push(("x-memory-actor-session-id", native));
    let begun = call(
        &h.http,
        "memory_handoff_begin",
        json!({"workspace":"default","project":"scratch","summary":"synthetic secret body"}),
        &alice,
    )
    .await;
    let id = begun["handoff_id"].as_str().unwrap();
    // Trusted actor provenance plus the existing registration yields a receipt.
    let first = call(
        &h.http,
        "memory_handoff_accept",
        json!({"workspace":"default","project":"scratch","handoff_id":id}),
        &alice,
    )
    .await;
    assert_eq!(first["status"], "claimed");
    assert_eq!(first["receipt"]["accepted_by_session"], session.to_string());
    let replay = call(
        &h.http,
        "memory_handoff_accept",
        json!({"workspace":"default","project":"scratch","handoff_id":id}),
        &alice,
    )
    .await;
    assert_eq!(replay["status"], "already_accepted");
    assert!(replay["handoff"].is_null());
    assert_eq!(replay["receipt"], first["receipt"]);
    let page = call(
        &h.http,
        "memory_handoff_receipts",
        json!({"session_id":native}),
        &alice,
    )
    .await;
    assert_eq!(page["workspace"], "default");
    assert_eq!(page["project"], "scratch");
    assert_eq!(page["session_id"], session.to_string());
    assert_eq!(page["receipts"].as_array().unwrap().len(), 1);
    assert_eq!(page["complete"], true);
    assert!(!page.to_string().contains("synthetic secret body"));
    for args in [
        json!({"session_id":native,"workspace":"default","project":"foreign"}),
        json!({"session_id":native,"workspace":"default"}),
        json!({"session_id":"unregistered"}),
        json!({"session_id":native,"after":"-1"}),
    ] {
        assert!(
            call_raw(&h.http, "memory_handoff_receipts", args, &alice)
                .await
                .get("error")
                .is_some()
        );
    }
    assert!(
        call_raw(
            &h.http,
            "memory_handoff_receipts",
            json!({"session_id":native}),
            &proxied("x-memory-actor-user", "bob")
        )
        .await
        .get("error")
        .is_some()
    );

    // Root has authority to accept a shared baton, but its untrusted routing
    // header still cannot manufacture evidence for a native session.
    let unowned = SessionId::from_native("unowned-receipt-session");
    h.store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: unowned,
            workspace_id: h.ws,
            project_id: h.proj,
            agent_kind: AgentKind::Codex,
            cwd: None,
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    begin(&h.http, "raw header synthetic baton", &root_headers()).await;
    let mut raw = root_headers();
    raw.push(("x-memory-actor-session-id", "unowned-receipt-session"));
    let legacy = call(
        &h.http,
        "memory_handoff_accept",
        json!({"workspace":"default","project":"scratch"}),
        &raw,
    )
    .await;
    assert_eq!(legacy["status"], "claimed");
    assert!(legacy["receipt"].is_null());
    let page = call(
        &h.http,
        "memory_handoff_receipts",
        json!({"session_id":"unowned-receipt-session"}),
        &root_headers(),
    )
    .await;
    assert!(page["receipts"].as_array().unwrap().is_empty());
    // Legacy authorization still allows a shared claim, but neither a foreign,
    // missing, nor harness-mismatched trusted coordinate can create evidence.
    let mut wrong_agent = alice.clone();
    wrong_agent.push(("x-memory-actor-agent", "claude-code"));
    for headers in [
        with_session(proxied("x-memory-actor-user", "bob"), native),
        with_session(proxied("x-memory-actor-user", "alice"), "unregistered"),
        wrong_agent,
    ] {
        call(
            &h.http,
            "memory_handoff_begin",
            json!({
                "workspace":"default", "project":"scratch",
                "summary":"synthetic legacy shared", "shared":true
            }),
            &root_headers(),
        )
        .await;
        let accepted = call(
            &h.http,
            "memory_handoff_accept",
            json!({"workspace":"default","project":"scratch"}),
            &headers,
        )
        .await;
        assert_eq!(accepted["status"], "claimed");
        assert!(accepted["receipt"].is_null());
        let evidence = call(
            &h.http,
            "memory_handoff_receipts",
            json!({"session_id":native}),
            &alice,
        )
        .await;
        assert_eq!(
            evidence["receipts"].as_array().unwrap().len(),
            1,
            "only the original correctly bound acceptance is evidence"
        );
    }
}
