//! `/messages*` behind the real bearer middleware.
//!
//! These routes exist so a non-root operator can use `ai-memory message`, which
//! `/admin/messages*` refuses on a multi-user server. They are therefore a
//! non-root path to other projects' mail, and every test here attempts a
//! crossing the per-project grants or admission chain must refuse, with root
//! or a granted user as the control.

use std::sync::Arc;

use ai_memory_core::{
    AgentKind, ApiCredentialId, MessageBox, MessageNature, NewAgentMessage, NewUser, ProjectId,
    SKIP_ADMISSION_CHAIN_HEADER, SanitizeConfig, Sanitizer, UserId, UserRole, WorkspaceId,
};
use ai_memory_mcp::auth::{AuthState, require_bearer};
use ai_memory_mcp::messages::{MessageState, router};
use ai_memory_store::{AccessMode, GrantLevel, Store, TokenPepper, generate_api_key, hash_token};
use ai_memory_wiki::{AdmissionChain, AdmissionOp, FailurePolicy, WebhookConfig, Wiki};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const ROOT: &str = "root-token";

struct Fixture {
    app: Router,
    store: Store,
    ws: WorkspaceId,
    open_a: ProjectId,
    open_b: ProjectId,
    secret: ProjectId,
    read_only: ProjectId,
    alice: String,
    _tmp: TempDir,
}

async fn rejecting_webhook() -> String {
    let app = Router::new().route(
        "/hook",
        axum::routing::post(|| async { StatusCode::FORBIDDEN }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn fixture(reject_admission: bool) -> Fixture {
    fixture_with(reject_admission, Sanitizer::builtin()).await
}

async fn fixture_with(reject_admission: bool, sanitizer: Sanitizer) -> Fixture {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store.writer.get_or_create_workspace("w").await.unwrap();
    let mut projects = Vec::new();
    for name in ["open-a", "open-b", "secret", "read-only"] {
        projects.push(
            store
                .writer
                .get_or_create_project(ws, name, None)
                .await
                .unwrap(),
        );
    }
    let [open_a, open_b, secret, read_only] = projects[..] else {
        panic!("four projects");
    };
    for project in [secret, read_only] {
        store
            .writer
            .set_access_mode(project, AccessMode::Restricted)
            .await
            .unwrap();
    }
    let pepper = TokenPepper::new("message-routes");
    let user: UserId = store
        .writer
        .create_human_user(
            NewUser {
                username: "alice".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    store
        .writer
        .grant_memory(user, read_only, GrantLevel::Read, None)
        .await
        .unwrap();
    let alice = generate_api_key().unwrap();
    store
        .writer
        .create_api_credential(
            ApiCredentialId::new(),
            user,
            "test".into(),
            hash_token(&alice, &pepper),
            None,
        )
        .await
        .unwrap();

    let mut wiki = Wiki::new(tmp.path(), store.writer.clone())
        .unwrap()
        .with_store_reader(store.reader.clone())
        .with_sanitizer(sanitizer);
    if reject_admission {
        wiki = wiki.with_admission_chain(
            AdmissionChain::new(vec![WebhookConfig {
                name: "mail-gate".into(),
                url: rejecting_webhook().await,
                timeout_ms: 2_000,
                failure_policy: FailurePolicy::Reject,
                events: vec![AdmissionOp::MessagePop, AdmissionOp::MessageCancel],
                blocking: true,
                headers: Default::default(),
                projects: Default::default(),
            }])
            .unwrap(),
        );
    }
    let auth = Arc::new(AuthState::new(Some(ROOT.into())).with_multiuser(
        pepper,
        store.reader.clone(),
        store.writer.clone(),
    ));
    let app = router(MessageState {
        reader: store.reader.clone(),
        writer: store.writer.clone(),
        wiki,
        trusted_proxy_identity: false,
    })
    .layer(axum::middleware::from_fn_with_state(auth, require_bearer));
    Fixture {
        app,
        store,
        ws,
        open_a,
        open_b,
        secret,
        read_only,
        alice,
        _tmp: tmp,
    }
}

impl Fixture {
    async fn seed(&self, from: ProjectId, to: ProjectId) -> String {
        self.store
            .writer
            .insert_message(sanitized(NewAgentMessage {
                from_workspace_id: self.ws,
                from_project_id: from,
                from_agent: AgentKind::Other,
                from_session_id: None,
                from_owner_user: None,
                to_workspace_id: self.ws,
                to_project_id: to,
                to_agent: None,
                to_session: None,
                subject: None,
                body: "mail-body-sentinel".into(),
                nature: MessageNature::Unknown,
                intent: None,
                to_environment: None,
                evidence: None,
                expires_at: None,
                broadcast: false,
            }))
            .await
            .unwrap()
            .to_string()
    }

    async fn pending(&self, project: ProjectId, mailbox: MessageBox) -> usize {
        self.store
            .reader
            .list_messages(self.ws, project, mailbox, 10)
            .await
            .unwrap()
            .len()
    }

    async fn post(&self, token: Option<&str>, uri: &str, body: Value) -> (StatusCode, Value) {
        self.post_with(token, uri, body, None).await
    }

    async fn post_with(
        &self,
        token: Option<&str>,
        uri: &str,
        body: Value,
        skip: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        if let Some(skip) = skip {
            req = req.header(SKIP_ADMISSION_CHAIN_HEADER, skip);
        }
        reply(
            self.app.clone(),
            req.body(Body::from(body.to_string())).unwrap(),
        )
        .await
    }

    async fn list(&self, token: &str, project: &str, mailbox: &str) -> (StatusCode, Value) {
        let req = Request::builder()
            .uri(format!(
                "/messages?workspace=w&project={project}&box={mailbox}"
            ))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        reply(self.app.clone(), req).await
    }
}

async fn reply(app: Router, req: Request<Body>) -> (StatusCode, Value) {
    let response = app.oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn send_body(from: &str, to: &str) -> Value {
    json!({
        "from_workspace": "w", "from_project": from,
        "to_workspace": "w", "to_project": to,
        "body": "hello"
    })
}

fn scope(project: &str) -> Value {
    json!({ "workspace": "w", "project": project })
}

/// The reported defect: a normal API key can run every message operation.
#[tokio::test]
async fn a_database_user_round_trips_mail_between_open_projects() {
    let f = fixture(false).await;
    let token = f.alice.as_str();

    let (status, sent) = f
        .post(Some(token), "/messages/send", send_body("open-a", "open-b"))
        .await;
    assert_eq!(status, StatusCode::OK, "{sent}");

    let (status, inbox) = f.list(token, "open-b", "inbox").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["messages"][0]["from_owner_user"], "user:alice");

    let (status, popped) = f.post(Some(token), "/messages/pop", scope("open-b")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(popped["message"]["body"], "hello");
    assert!(popped["security_notice"].is_string());
    let (_, again) = f.post(Some(token), "/messages/pop", scope("open-b")).await;
    assert!(again["message"].is_null(), "a message pops exactly once");

    f.post(Some(token), "/messages/send", send_body("open-a", "open-b"))
        .await;
    let (status, cancelled) = f
        .post(Some(token), "/messages/cancel", scope("open-a"))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled["cancelled"], 1);
}

#[tokio::test]
async fn an_ungranted_user_cannot_touch_a_restricted_projects_mail() {
    let f = fixture(false).await;
    let token = Some(f.alice.as_str());
    let to_secret = f.seed(f.open_a, f.secret).await;
    f.seed(f.secret, f.open_a).await;

    let (status, body) = f.list(&f.alice, "secret", "inbox").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!body.to_string().contains("mail-body-sentinel"), "{body}");

    let (status, body) = f.post(token, "/messages/pop", scope("secret")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!body.to_string().contains("mail-body-sentinel"), "{body}");
    let (status, _) = f
        .post(
            token,
            "/messages/pop",
            json!({ "workspace": "w", "project": "secret", "message_id": to_secret }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a known id is no way in");

    let (status, _) = f.post(token, "/messages/cancel", scope("secret")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = f
        .post(token, "/messages/send", send_body("open-a", "secret"))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "delivery is a write");
    let (status, _) = f
        .post(token, "/messages/send", send_body("secret", "open-b"))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "cannot send as the project");

    assert_eq!(f.pending(f.secret, MessageBox::Inbox).await, 1);
    assert_eq!(f.pending(f.secret, MessageBox::Outbox).await, 1);
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 0);

    // Control: root is not subject to project grants.
    let (status, popped) = f.post(Some(ROOT), "/messages/pop", scope("secret")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(popped["message"]["body"], "mail-body-sentinel");
}

#[tokio::test]
async fn a_read_grant_lists_but_cannot_change_a_mailbox() {
    let f = fixture(false).await;
    let token = Some(f.alice.as_str());
    f.seed(f.open_a, f.read_only).await;

    let (status, inbox) = f.list(&f.alice, "read-only", "inbox").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);

    let (status, _) = f.post(token, "/messages/pop", scope("read-only")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = f.post(token, "/messages/cancel", scope("read-only")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = f
        .post(token, "/messages/send", send_body("open-a", "read-only"))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(f.pending(f.read_only, MessageBox::Inbox).await, 1);

    // Control: a read grant is enough to name the project as the sender.
    let (status, _) = f
        .post(token, "/messages/send", send_body("read-only", "open-b"))
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_missing_or_unknown_bearer_is_refused() {
    let f = fixture(false).await;
    f.seed(f.open_a, f.open_b).await;
    for token in [None, Some("unknown-token")] {
        let (status, _) = f.post(token, "/messages/pop", scope("open-b")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}");
    }
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 1);
}

#[tokio::test]
async fn a_missing_project_is_a_json_404_and_is_never_created() {
    let f = fixture(false).await;
    let (status, body) = f.post(Some(ROOT), "/messages/pop", scope("typo")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The CLI tells this apart from an old server by the JSON `error`.
    assert!(body["error"].is_string(), "{body}");
}

#[tokio::test]
async fn an_unknown_receiving_agent_is_rejected_without_claiming() {
    let f = fixture(false).await;
    f.seed(f.open_a, f.open_b).await;
    let (status, _) = f
        .post(
            Some(f.alice.as_str()),
            "/messages/pop",
            json!({ "workspace": "w", "project": "open-b", "agent": "not-a-harness" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 1);
}

#[tokio::test]
async fn admission_refuses_pop_and_cancel_and_only_root_can_skip_it() {
    let f = fixture(true).await;
    let alice = Some(f.alice.as_str());
    f.seed(f.open_a, f.open_b).await;

    let (status, _) = f.post(alice, "/messages/pop", scope("open-b")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = f.post(alice, "/messages/cancel", scope("open-a")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // The loop-prevention header is root-only on this non-admin route.
    for uri_body in [
        ("/messages/pop", scope("open-b")),
        ("/messages/cancel", scope("open-a")),
    ] {
        let (status, _) = f
            .post_with(alice, uri_body.0, uri_body.1, Some("mail-gate"))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{}", uri_body.0);
    }
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 1);

    let (status, popped) = f
        .post_with(
            Some(ROOT),
            "/messages/pop",
            scope("open-b"),
            Some("mail-gate"),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(popped["message"]["body"], "mail-body-sentinel");
}

/// `to_session` and `session_id` on the routes `ai-memory message` uses
/// (#2745). A session of another operator and one that does not exist are
/// refused alike and queue nothing; mail addressed to a session pops only
/// for a caller naming that session, and only when it can see the session.
#[tokio::test]
async fn session_addressed_mail_is_refused_and_claimed_per_visible_session() {
    let f = fixture(false).await;
    let alice = Some(f.alice.as_str());
    for (native, owner) in [("s-alice", "user:alice"), ("s-bob", "user:bob")] {
        f.store
            .writer
            .begin_session(ai_memory_core::NewSession {
                occurred_at: None,
                id: ai_memory_core::SessionId::from_native(native),
                workspace_id: f.ws,
                project_id: f.open_b,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: Some(owner.into()),
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
    }
    let addressed = |session: &str| {
        let mut body = send_body("open-a", "open-b");
        body["to_session"] = json!(session);
        body
    };

    let (status, unknown) = f
        .post(alice, "/messages/send", addressed("never-registered"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{unknown}");
    let (status, hidden) = f.post(alice, "/messages/send", addressed("s-bob")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{hidden}");
    assert_eq!(unknown, hidden, "absent and hidden sessions read the same");
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 0);

    // An explicit blank is refused too, not queued as shared mail (#3108).
    for blank in ["", "   "] {
        let (status, error) = f.post(alice, "/messages/send", addressed(blank)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{blank:?}: {error}");
    }
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 0);
    // Control: `null` is shared delivery, and a receiver's blank `session_id`
    // still declares no session.
    let mut shared = send_body("open-a", "open-b");
    shared["to_session"] = Value::Null;
    let (status, sent) = f.post(alice, "/messages/send", shared).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    let mut no_session = scope("open-b");
    no_session["session_id"] = json!("");
    let (_, popped) = f.post(alice, "/messages/pop", no_session).await;
    assert_eq!(popped["message"]["id"], sent["message_id"], "{popped}");

    let (status, sent) = f.post(alice, "/messages/send", addressed("s-alice")).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(
        sent["to_session"],
        ai_memory_core::SessionId::from_native("s-alice").to_string(),
        "the reply confirms the address (#3112)"
    );
    let id = sent["message_id"].as_str().unwrap().to_owned();
    let (_, inbox) = f.list(&f.alice, "open-b", "inbox").await;
    assert_eq!(
        inbox["messages"][0]["to_session"],
        ai_memory_core::SessionId::from_native("s-alice").to_string()
    );

    // Root here carries no operator identity, so alice's session is hidden
    // from it: naming it is refused, and without it nothing pops.
    let mut as_alices_session = scope("open-b");
    as_alices_session["session_id"] = json!("s-alice");
    let (status, _) = f
        .post(Some(ROOT), "/messages/pop", as_alices_session.clone())
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for (token, mut body) in [(Some(ROOT), scope("open-b")), (alice, scope("open-b"))] {
        body["message_id"] = json!(id);
        let (status, popped) = f.post(token, "/messages/pop", body).await;
        assert_eq!(status, StatusCode::OK);
        assert!(popped["message"].is_null(), "{popped}");
    }
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 1);

    // Control: alice, naming her own session, claims it.
    let (status, popped) = f.post(alice, "/messages/pop", as_alices_session).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(popped["message"]["id"], id);

    // Control: a send that names no session keeps the plain reply.
    let (status, sent) = f
        .post(alice, "/messages/send", send_body("open-a", "open-b"))
        .await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert!(sent.get("to_session").is_none(), "{sent}");
}

/// `/messages/send` validates `expires_at` like the MCP tool (#2857): a past
/// or unparseable value is a 400 that queues nothing; a future one is listed
/// with its expiry. Once it has passed the message leaves the listing and a
/// pop by id is a 409 naming the reason.
#[tokio::test]
async fn message_expiry_is_validated_listed_and_refused_over_http() {
    let f = fixture(false).await;
    let alice = Some(f.alice.as_str());
    let expiring = |at: &str| {
        let mut body = send_body("open-a", "open-b");
        body["expires_at"] = json!(at);
        body
    };
    for refused in ["2020-01-01", "next tuesday"] {
        let (status, error) = f.post(alice, "/messages/send", expiring(refused)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}: {error}");
        assert!(
            error["error"].as_str().unwrap().contains("expires_at"),
            "{error}"
        );
    }
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 0);

    let (status, sent) = f
        .post(alice, "/messages/send", expiring("2999-01-01"))
        .await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["expires_at"], "2999-01-01T23:59:59.999999Z");
    let id = sent["message_id"].as_str().unwrap().to_owned();
    let (_, inbox) = f.list(&f.alice, "open-b", "inbox").await;
    assert_eq!(
        inbox["messages"][0]["expires_at"],
        "2999-01-01T23:59:59.999999Z"
    );

    rusqlite::Connection::open(f.store.db_path())
        .unwrap()
        .execute(
            "UPDATE agent_messages SET expires_at = ?1",
            [jiff::Timestamp::now().as_microsecond() - 1],
        )
        .unwrap();
    let (_, inbox) = f.list(&f.alice, "open-b", "inbox").await;
    assert_eq!(inbox["messages"], json!([]));
    let mut by_id = scope("open-b");
    by_id["message_id"] = json!(id);
    let (status, error) = f.post(alice, "/messages/pop", by_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert!(
        error["error"].as_str().unwrap().contains("message_expired"),
        "{error}"
    );
}

/// `POST /messages/send` takes `intent` (#2986) like `nature`: a declared
/// value is listed and popped back, and an unknown one is refused with
/// nothing queued.
#[tokio::test]
async fn sender_declared_intent_is_validated_listed_and_popped_over_http() {
    let f = fixture(false).await;
    let alice = Some(f.alice.as_str());
    let with_intent = |intent: &str| {
        let mut body = send_body("open-a", "open-b");
        body["intent"] = json!(intent);
        body
    };
    let (status, error) = f.post(alice, "/messages/send", with_intent("urgent")).await;
    assert!(status.is_client_error(), "{status}: {error}");
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 0);

    let (status, sent) = f
        .post(alice, "/messages/send", with_intent("information"))
        .await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    let (_, inbox) = f.list(&f.alice, "open-b", "inbox").await;
    assert_eq!(inbox["messages"][0]["intent"], "information");
    let (_, popped) = f.post(alice, "/messages/pop", scope("open-b")).await;
    assert_eq!(popped["message"]["intent"], "information");
}

/// `to_environment` over HTTP (#3008): echoed on send so an older server's
/// silent drop is detectable; a malformed label is refused with nothing
/// queued; a pop without the label or with another gets nothing; an ungranted
/// user declaring the right label cannot pop a restricted inbox's message
/// even by id. Controls: the declaring caller claims it once, and root claims
/// the restricted one with the label.
#[tokio::test]
async fn environment_addressed_mail_is_routed_but_never_authorizes_over_http() {
    let f = fixture(false).await;
    let alice = Some(f.alice.as_str());
    let addressed = |to: &str, label: &str| {
        let mut body = send_body("open-a", to);
        body["to_environment"] = json!(label);
        body
    };
    let (status, error) = f
        .post(alice, "/messages/send", addressed("open-b", "Laptop"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 0);

    // An explicit blank is refused too, not queued as shared mail (#3045).
    for blank in ["", "   "] {
        let (status, error) = f
            .post(alice, "/messages/send", addressed("open-b", blank))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{blank:?}: {error}");
    }
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 0);
    // Control: `null` is shared delivery, claimable without a label.
    let mut shared = send_body("open-a", "open-b");
    shared["to_environment"] = Value::Null;
    let (status, sent) = f.post(alice, "/messages/send", shared).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert!(
        sent.get("to_environment").is_none_or(Value::is_null),
        "{sent}"
    );
    let (_, popped) = f.post(alice, "/messages/pop", scope("open-b")).await;
    assert_eq!(popped["message"]["id"], sent["message_id"], "{popped}");

    let (status, sent) = f
        .post(alice, "/messages/send", addressed("open-b", "laptop"))
        .await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["to_environment"], "laptop");
    let id = sent["message_id"].as_str().unwrap().to_owned();
    for environment in [None, Some("desk")] {
        let mut body = scope("open-b");
        body["message_id"] = json!(id);
        if let Some(environment) = environment {
            body["environment"] = json!(environment);
        }
        let (status, popped) = f.post(alice, "/messages/pop", body).await;
        assert_eq!(status, StatusCode::OK);
        assert!(popped["message"].is_null(), "{environment:?}: {popped}");
    }
    let mut body = scope("open-b");
    body["environment"] = json!("laptop");
    let (_, popped) = f.post(alice, "/messages/pop", body.clone()).await;
    assert_eq!(popped["message"]["id"], json!(id));
    assert_eq!(popped["message"]["to_environment"], "laptop");
    let (_, again) = f.post(alice, "/messages/pop", body).await;
    assert!(again["message"].is_null(), "claimed once: {again}");

    // A restricted inbox: the label is no way past the missing grant.
    let (status, sent) = f
        .post(Some(ROOT), "/messages/send", addressed("secret", "laptop"))
        .await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    let secret_id = sent["message_id"].as_str().unwrap().to_owned();
    let (status, body) = f
        .post(
            alice,
            "/messages/pop",
            json!({ "workspace": "w", "project": "secret",
                    "message_id": secret_id, "environment": "laptop" }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(f.pending(f.secret, MessageBox::Inbox).await, 1);
    let (status, popped) = f
        .post(
            Some(ROOT),
            "/messages/pop",
            json!({ "workspace": "w", "project": "secret", "environment": "laptop" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(popped["message"]["id"], json!(secret_id));
}

/// `GET /messages?claimable_only=true` (#2856) filters with the pop's own
/// claimant: without a session only unaddressed mail is listed, a visible
/// `session_id` adds its mail, a hidden one is refused, and the response says
/// the filter ran so an older server's unfiltered answer is detectable.
#[tokio::test]
async fn claimable_only_lists_per_visible_session_over_http() {
    let f = fixture(false).await;
    let alice = Some(f.alice.as_str());
    for (native, owner) in [("s-alice", "user:alice"), ("s-bob", "user:bob")] {
        f.store
            .writer
            .begin_session(ai_memory_core::NewSession {
                occurred_at: None,
                id: ai_memory_core::SessionId::from_native(native),
                workspace_id: f.ws,
                project_id: f.open_b,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: Some(owner.into()),
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
    }
    f.seed(f.open_a, f.open_b).await;
    let mut addressed = send_body("open-a", "open-b");
    addressed["to_session"] = json!("s-alice");
    let (status, sent) = f.post(alice, "/messages/send", addressed).await;
    assert_eq!(status, StatusCode::OK, "{sent}");

    let get = |query: &str| {
        let req = Request::builder()
            .uri(format!("/messages?workspace=w&project=open-b&{query}"))
            .header("authorization", format!("Bearer {}", f.alice))
            .body(Body::empty())
            .unwrap();
        reply(f.app.clone(), req)
    };
    let (status, plain) = get("box=inbox").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(plain["messages"].as_array().unwrap().len(), 2);
    assert!(plain.get("claimable_only").is_none());

    let (_, shared_only) = get("claimable_only=true").await;
    assert_eq!(shared_only["claimable_only"], true);
    assert_eq!(shared_only["messages"].as_array().unwrap().len(), 1);
    let (_, own) = get("claimable_only=true&session_id=s-alice").await;
    assert_eq!(own["messages"].as_array().unwrap().len(), 2);
    let (status, hidden) = get("claimable_only=true&session_id=s-bob").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{hidden}");
    let (status, _) = get("session_id=s-alice").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// `POST /messages/send` with `broadcast` (#2855): echoed so a client can
/// tell an older server's claim-once queueing apart, refused with
/// `to_session`, and popped once by each visible session through
/// `/messages/pop`, while a pop without a session gets nothing and a hidden
/// session is refused.
#[tokio::test]
async fn broadcast_is_echoed_refused_with_to_session_and_popped_per_session_over_http() {
    let f = fixture(false).await;
    let alice = Some(f.alice.as_str());
    for (native, owner) in [
        ("s-alice", "user:alice"),
        ("s-alice-2", "user:alice"),
        ("s-bob", "user:bob"),
    ] {
        f.store
            .writer
            .begin_session(ai_memory_core::NewSession {
                occurred_at: None,
                id: ai_memory_core::SessionId::from_native(native),
                workspace_id: f.ws,
                project_id: f.open_b,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: Some(owner.into()),
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
    }
    let mut both = send_body("open-a", "open-b");
    both["broadcast"] = json!(true);
    both["to_session"] = json!("s-alice");
    let (status, error) = f.post(alice, "/messages/send", both).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(error["error"].as_str().unwrap().contains("broadcast"));

    let (_, plain) = f
        .post(alice, "/messages/send", send_body("open-a", "open-b"))
        .await;
    assert!(plain.get("broadcast").is_none(), "{plain}");
    assert!(plain.get("expires_at").is_none(), "{plain}");
    let (_, popped) = f.post(alice, "/messages/pop", scope("open-b")).await;
    assert!(!popped["message"].is_null(), "drain the claim-once mail");

    let mut body = send_body("open-a", "open-b");
    body["broadcast"] = json!(true);
    body["expires_at"] = json!("2999-01-01T00:00:00.123456789Z");
    let (status, sent) = f.post(alice, "/messages/send", body).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["broadcast"], true);
    assert_eq!(sent["expires_at"], "2999-01-01T00:00:00.123456Z");
    let (_, inbox) = f.list(&f.alice, "open-b", "inbox").await;
    assert_eq!(inbox["messages"][0]["expires_at"], sent["expires_at"]);
    let id = sent["message_id"].as_str().unwrap().to_owned();

    let (_, none) = f.post(alice, "/messages/pop", scope("open-b")).await;
    assert!(none["message"].is_null(), "no session, no claim: {none}");
    let mut hidden = scope("open-b");
    hidden["session_id"] = json!("s-bob");
    let (status, _) = f.post(alice, "/messages/pop", hidden).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for session in ["s-alice", "s-alice-2"] {
        let mut as_session = scope("open-b");
        as_session["session_id"] = json!(session);
        let (status, popped) = f.post(alice, "/messages/pop", as_session.clone()).await;
        assert_eq!(status, StatusCode::OK, "{popped}");
        assert_eq!(popped["message"]["id"], id.as_str(), "{session}");
        assert_eq!(popped["message"]["broadcast"], true);
        let (_, again) = f.post(alice, "/messages/pop", as_session).await;
        assert!(again["message"].is_null(), "{session}: {again}");
    }
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 1);
}

#[tokio::test]
async fn a_named_session_claims_as_its_recorded_harness() {
    let f = fixture(false).await;
    let alice = Some(f.alice.as_str());
    f.store
        .writer
        .begin_session(ai_memory_core::NewSession {
            occurred_at: None,
            id: ai_memory_core::SessionId::from_native("s-claude"),
            workspace_id: f.ws,
            project_id: f.open_b,
            agent_kind: AgentKind::ClaudeCode,
            cwd: None,
            actor_user: Some("user:alice".into()),
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    let mut ids = Vec::new();
    for (to_agent, body) in [
        (AgentKind::Codex, "for codex"),
        (AgentKind::ClaudeCode, "for claude-code"),
    ] {
        let id = f
            .store
            .writer
            .insert_message(sanitized(NewAgentMessage {
                from_workspace_id: f.ws,
                from_project_id: f.open_a,
                from_agent: AgentKind::Other,
                from_session_id: None,
                from_owner_user: None,
                to_workspace_id: f.ws,
                to_project_id: f.open_b,
                to_agent: Some(to_agent),
                to_session: None,
                subject: None,
                body: body.into(),
                nature: MessageNature::Unknown,
                intent: None,
                to_environment: None,
                evidence: None,
                expires_at: None,
                broadcast: false,
            }))
            .await
            .unwrap();
        ids.push(id.to_string());
    }

    let req = Request::builder()
        .uri("/messages?workspace=w&project=open-b&claimable_only=true&session_id=s-claude&agent=codex")
        .header("authorization", format!("Bearer {}", f.alice))
        .body(Body::empty())
        .unwrap();
    let (status, listed) = reply(f.app.clone(), req).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let listed: Vec<_> = listed["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].clone())
        .collect();
    assert_eq!(
        listed,
        vec![json!(ids[1])],
        "the listing claims as claude-code too"
    );

    let mut as_claude_declaring_codex = scope("open-b");
    as_claude_declaring_codex["session_id"] = json!("s-claude");
    as_claude_declaring_codex["agent"] = json!("codex");

    let mut codex_mail = as_claude_declaring_codex.clone();
    codex_mail["message_id"] = json!(ids[0]);
    let (status, popped) = f.post(alice, "/messages/pop", codex_mail).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        popped["message"].is_null(),
        "a claude-code session collected codex mail: {popped}"
    );

    let (status, popped) = f
        .post(alice, "/messages/pop", as_claude_declaring_codex)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(popped["message"]["id"], ids[1], "{popped}");
    assert_eq!(f.pending(f.open_b, MessageBox::Inbox).await, 1);
}

/// Seal a handoff or message as the writer requires, with the built-in rules.
fn sanitized<T: ai_memory_core::Scrub>(value: T) -> ai_memory_core::Sanitized<T> {
    ai_memory_core::Sanitized::new(value, &ai_memory_core::Sanitizer::builtin())
}

#[tokio::test]
async fn send_scrubs_with_the_configured_sanitizer() {
    let sanitizer = Sanitizer::new(&SanitizeConfig {
        extra_patterns: vec!["PRIVATE_MARKER".into()],
        allowlist: Vec::new(),
    })
    .unwrap();
    let f = fixture_with(false, sanitizer).await;
    let token = format!("ghp_{}", "c4n4ry".repeat(6));
    let leak = format!("PRIVATE_MARKER {token}");
    let (status, reply) = f
        .post(
            Some(ROOT),
            "/messages/send",
            json!({
                "from_workspace": "w", "from_project": "open-a",
                "to_workspace": "w", "to_project": "open-b",
                "body": leak, "subject": leak, "evidence": leak, "nature": "measured"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let mail = f
        .store
        .reader
        .list_messages(f.ws, f.open_b, MessageBox::Inbox, 10)
        .await
        .unwrap();
    for text in [
        &mail[0].body,
        mail[0].subject.as_ref().unwrap(),
        mail[0].evidence.as_ref().unwrap(),
    ] {
        assert!(!text.contains("PRIVATE_MARKER"), "{text}");
        assert!(!text.contains(&token), "{text}");
    }
}

#[tokio::test]
async fn listing_without_bodies_keeps_metadata_and_pop_returns_the_body() {
    let f = fixture(false).await;
    let mut first = send_body("open-a", "open-b");
    first["body"] = json!("Olá 界 😀");
    first["subject"] = json!("first");
    first["evidence"] = json!("evidência");
    let (status, sent) = f.post(Some(ROOT), "/messages/send", first).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    let (status, sent) = f
        .post(Some(ROOT), "/messages/send", send_body("open-a", "open-b"))
        .await;
    assert_eq!(status, StatusCode::OK, "{sent}");

    let get = |query: String| {
        let app = f.app.clone();
        async move {
            let req = Request::builder()
                .uri(format!("/messages?workspace=w&{query}"))
                .header("authorization", format!("Bearer {ROOT}"))
                .body(Body::empty())
                .unwrap();
            reply(app, req).await
        }
    };

    for query in [
        "project=open-b&box=inbox",
        "project=open-a&box=outbox",
        "project=open-b&box=inbox&claimable_only=true&agent=codex",
        "project=open-b&box=inbox&limit=1",
    ] {
        let (status, full) = get(query.to_owned()).await;
        assert_eq!(status, StatusCode::OK, "{full}");
        assert!(!full["messages"].as_array().unwrap().is_empty(), "{full}");
        let (_, explicit) = get(format!("{query}&include_body=true")).await;
        assert_eq!(full, explicit);

        let (status, summary) = get(format!("{query}&include_body=false")).await;
        assert_eq!(status, StatusCode::OK, "{summary}");
        let mut expected = full.clone();
        for m in expected["messages"].as_array_mut().unwrap() {
            let obj = m.as_object_mut().unwrap();
            let body = obj.remove("body").unwrap();
            obj.insert(
                "body_chars".into(),
                json!(body.as_str().unwrap().chars().count()),
            );
            let evidence = obj.remove("evidence").unwrap();
            if let Some(text) = evidence.as_str() {
                obj.insert("evidence_chars".into(), json!(text.chars().count()));
            }
        }
        assert_eq!(summary, expected, "{query}");
    }

    let (_, summary) = get("project=open-b&include_body=false".into()).await;
    assert_eq!(summary["messages"][0]["body_chars"], 7);
    assert_eq!(summary["messages"][0]["evidence_chars"], 9);
    assert!(summary["messages"][1].get("evidence_chars").is_none());

    let (status, _) = get("project=open-b&include_body=invalid".into()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, popped) = f.post(Some(ROOT), "/messages/pop", scope("open-b")).await;
    assert_eq!(status, StatusCode::OK, "{popped}");
    assert_eq!(popped["message"]["body"], "Olá 界 😀");
    assert_eq!(popped["message"]["evidence"], "evidência");
}
