//! `memory_message_list`'s `receipt_for` (#3012) through the production auth
//! stack.
//!
//! A session whose `memory_message_pop` committed but whose response was lost
//! asks, by exact message id, whether it won the claim. Only the session and
//! operator that claimed the message read `claimed_by_caller`; the losing
//! sibling session of the same operator, another operator, another project,
//! pending mail and a caller whose access was revoked learn nothing. Every call
//! goes through `require_bearer` with real `aim_` DB-user tokens on a
//! restricted recipient project (`docs/security-boundaries.md` row 32k).

use ai_memory_core::{
    ActorContext, AgentKind, ApiCredentialId, IdentityKey, NewSession, NewUser, ProjectId,
    SessionId, UserId, UserRole, WorkspaceId,
};
use ai_memory_mcp::AiMemoryServer;
use ai_memory_mcp::auth::{AuthState, require_bearer};
use ai_memory_store::{AccessMode, GrantLevel, Store, TokenPepper, generate_api_key, hash_token};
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
const PEPPER: &str = "test-pepper-message-receipt-1234567890";
const SENDER: &str = "shared";
const INBOX: &str = "inbox";
const SESSION_A: &str = "codex-session-a";
const SESSION_B: &str = "codex-session-b";

struct Harness {
    http: Router,
    store: Store,
    ws: WorkspaceId,
    inbox: ProjectId,
    _tmp: TempDir,
}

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
    store
        .writer
        .get_or_create_project(ws, SENDER, None)
        .await
        .expect("sender");
    let inbox = store
        .writer
        .get_or_create_project(ws, INBOX, None)
        .await
        .expect("inbox");
    store
        .writer
        .set_access_mode(inbox, AccessMode::Restricted)
        .await
        .expect("restrict inbox");
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).expect("wiki");
    let server =
        AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, baked).with_wiki(wiki);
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
        inbox,
        _tmp: tmp,
    }
}

/// A DB user with an `aim_` token and write on the restricted inbox.
async fn db_user(h: &Harness, username: &str) -> (String, UserId) {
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
        .grant_memory(id, h.inbox, GrantLevel::Write, None)
        .await
        .expect("grant");
    (token, id)
}

/// A Codex session in the inbox project owned by `user`.
async fn session(h: &Harness, native: &str, user: &str) {
    h.store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: SessionId::from_native(native),
            workspace_id: h.ws,
            project_id: h.inbox,
            agent_kind: AgentKind::Codex,
            cwd: Some("/repo".into()),
            actor_user: Some(IdentityKey::User(user.into()).storage_key()),
            origin: None,
            lineage: None,
        })
        .await
        .expect("session");
}

/// One `tools/call` as `bearer`, forwarding `session` as the hook session a
/// session-aware client sends. `Err` carries the refusal.
async fn call(
    h: &Harness,
    bearer: &str,
    session: Option<&str>,
    name: &str,
    arguments: Value,
) -> Result<Value, String> {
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
        .header("accept", "application/json, text/event-stream")
        .header("authorization", format!("Bearer {bearer}"));
    if let Some(session) = session {
        req = req.header("x-memory-actor-session-id", session);
    }
    let resp = h
        .http
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).expect("mcp req"))
        .await
        .expect("oneshot");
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
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("missing result.content: {text}"))
        .iter()
        .filter_map(|i| i.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    if v.pointer("/result/isError").and_then(Value::as_bool) == Some(true) {
        return Err(joined);
    }
    Ok(serde_json::from_str(&joined)
        .unwrap_or_else(|e| panic!("tool text not JSON: {joined}: {e}")))
}

async fn send(h: &Harness, body: &str) -> String {
    let sent = call(
        h,
        ROOT_TOKEN,
        None,
        "memory_message_send",
        json!({
            "from_workspace": "default", "from_project": SENDER,
            "to_workspace": "default", "to_project": INBOX, "body": body,
        }),
    )
    .await
    .expect("root sends");
    sent["message_id"].as_str().expect("id").to_owned()
}

/// `receipt_for` in `project` (the inbox unless named), with extra args.
async fn receipt(
    h: &Harness,
    bearer: &str,
    session: Option<&str>,
    id: &str,
    extra: Value,
) -> Result<Value, String> {
    let mut args = json!({ "workspace": "default", "project": INBOX, "receipt_for": id });
    if let (Some(map), Value::Object(extra)) = (args.as_object_mut(), extra) {
        map.extend(extra);
    }
    call(h, bearer, session, "memory_message_list", args)
        .await
        .map(|v| v["receipt"].clone())
}

fn unknown(id: &str) -> Value {
    json!({ "message_id": id, "result": "unknown" })
}

#[tokio::test]
async fn only_the_winning_session_reads_its_claim_receipt() {
    let h = harness().await;
    let (alice, alice_id) = db_user(&h, "alice").await;
    let (bob, _) = db_user(&h, "bob").await;
    session(&h, SESSION_A, "alice").await;
    session(&h, SESSION_B, "alice").await;
    let m = send(&h, "M").await;
    let n = send(&h, "N").await;

    // A and B race for M by id: A wins, B gets nothing.
    let pop = |session| {
        call(
            &h,
            &alice,
            Some(session),
            "memory_message_pop",
            json!({ "workspace": "default", "project": INBOX, "message_id": m }),
        )
    };
    let won = pop(SESSION_A).await.expect("A pops");
    let lost = pop(SESSION_B).await.expect("B pops");
    assert_eq!(won["message"]["body"], "M");
    assert!(lost["message"].is_null());
    let claimed_at = won["message"]["claimed_at"].clone();
    assert!(claimed_at.is_string(), "{won}");

    // A's response was lost: its receipt says it won, repeatedly, without
    // the body or anyone's identity.
    let own = json!({ "message_id": m, "result": "claimed_by_caller", "claimed_at": claimed_at });
    for _ in 0..2 {
        assert_eq!(
            receipt(&h, &alice, Some(SESSION_A), &m, json!({}))
                .await
                .unwrap(),
            own
        );
    }
    // Static control: alice's static client names its own session A.
    assert_eq!(
        receipt(&h, &alice, None, &m, json!({ "session_id": SESSION_A }))
            .await
            .unwrap(),
        own
    );

    // The losing session of the same operator learns nothing.
    assert_eq!(
        receipt(&h, &alice, Some(SESSION_B), &m, json!({}))
            .await
            .unwrap(),
        unknown(&m)
    );
    // A static call naming no session has no claim to prove.
    assert_eq!(
        receipt(&h, &alice, None, &m, json!({})).await.unwrap(),
        unknown(&m)
    );
    // Pending mail reads as unknown, and the lookups claimed nothing.
    assert_eq!(
        receipt(&h, &alice, Some(SESSION_A), &n, json!({}))
            .await
            .unwrap(),
        unknown(&n)
    );
    assert_eq!(
        h.store
            .reader
            .pending_message_count(h.ws, h.inbox)
            .await
            .unwrap(),
        1
    );

    // Another operator cannot borrow alice's session: forwarded as its hook
    // session it is not bob's, and declared it is refused outright.
    assert_eq!(
        receipt(&h, &bob, Some(SESSION_A), &m, json!({}))
            .await
            .unwrap(),
        unknown(&m)
    );
    let refused = receipt(&h, &bob, None, &m, json!({ "session_id": SESSION_A }))
        .await
        .expect_err("bob cannot name alice's session");
    assert!(refused.contains("not a session you can see"), "{refused}");

    // The id looked up in another project's inbox is foreign mail.
    assert_eq!(
        receipt(
            &h,
            &alice,
            Some(SESSION_A),
            &m,
            json!({ "project": SENDER })
        )
        .await
        .unwrap(),
        unknown(&m)
    );

    // Once alice's access to the inbox is revoked the receipt is refused.
    assert!(
        h.store
            .writer
            .revoke_memory(alice_id, h.inbox, None)
            .await
            .unwrap()
    );
    receipt(&h, &alice, Some(SESSION_A), &m, json!({}))
        .await
        .expect_err("a revoked operator cannot read the receipt");
}

#[tokio::test]
async fn receipt_for_needs_an_exact_id_and_a_named_inbox() {
    let h = harness().await;
    let (alice, _) = db_user(&h, "alice").await;
    session(&h, SESSION_A, "alice").await;
    let m = send(&h, "M").await;

    for (args, expected) in [
        (
            json!({ "receipt_for": "" }),
            "receipt_for must be a message id",
        ),
        (
            json!({ "receipt_for": m, "claimable_only": true }),
            "cannot be combined",
        ),
        (json!({ "receipt_for": m, "box": "outbox" }), "inbox only"),
    ] {
        let mut full = json!({ "workspace": "default", "project": INBOX });
        if let (Some(map), Value::Object(extra)) = (full.as_object_mut(), args) {
            map.extend(extra);
        }
        let err = call(&h, &alice, Some(SESSION_A), "memory_message_list", full)
            .await
            .expect_err("refused");
        assert!(err.contains(expected), "{expected}: {err}");
    }
    // A guessed inbox is refused rather than answered `unknown`.
    let err = call(
        &h,
        &alice,
        None,
        "memory_message_list",
        json!({ "receipt_for": m, "session_id": SESSION_A }),
    )
    .await
    .expect_err("an inferred scope is refused");
    assert!(err.contains("refusing to look up a receipt in"), "{err}");
    // Nothing was claimed by any of it.
    assert_eq!(
        h.store
            .reader
            .pending_message_count(h.ws, h.inbox)
            .await
            .unwrap(),
        1
    );
}
