//! Session-addressed mail (#2745): `memory_message_send`'s `to_session` and
//! `memory_message_pop`'s `session_id`.
//!
//! Two sessions of one harness work in one project. Mail addressed to one of
//! them must be claimable by that session alone, by queue pop and by id, and
//! the address must name a session the sender can see in the recipient
//! project. An unknown session and one in another project or of another
//! operator get the same refusal, so `to_session` cannot be used to learn
//! which session ids exist (`docs/security-boundaries.md` row 8m).
//!
//! Every call goes through the real streamable-HTTP MCP transport. A test
//! layer turns `x-test-user` into the authenticated `ActorContext` the auth
//! middleware would attach, so operator ownership is exercised as deployed.

use ai_memory_core::{ActorContext, AgentKind, IdentityKey, NewSession, ProjectId, SessionId};
use ai_memory_core::{MessageBox, WorkspaceId};
use ai_memory_mcp::AiMemoryServer;
use ai_memory_store::Store;
use ai_memory_wiki::Wiki;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const WS: &str = "default";
const SENDER: &str = "project-a";
const RECIPIENT: &str = "project-b";
const ELSEWHERE: &str = "project-c";
const SESSION_A: &str = "codex-session-a";
const SESSION_B: &str = "codex-session-b";
/// The same refusal for a session that does not exist and one the sender
/// cannot see: anything else would make `to_session` an existence oracle.
const NOT_VISIBLE: &str =
    "to_session is not a registered session you can see in the recipient project";

struct Harness {
    router: Router,
    store: Store,
    ws: WorkspaceId,
    a: ProjectId,
    b: ProjectId,
    c: ProjectId,
    _tmp: TempDir,
}

/// Who makes a call: the hook session a session-aware client forwards, and
/// the authenticated operator (`None` is a single-operator install).
#[derive(Clone, Copy)]
struct Caller {
    session: Option<&'static str>,
    user: Option<&'static str>,
}

const STATIC: Caller = Caller {
    session: None,
    user: None,
};

const fn as_session(session: &'static str) -> Caller {
    Caller {
        session: Some(session),
        user: None,
    }
}

impl Harness {
    async fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let store = Store::open(tmp.path()).expect("store");
        let ws = store.writer.get_or_create_workspace(WS).await.expect("ws");
        let mut ids = Vec::new();
        for name in [SENDER, RECIPIENT, ELSEWHERE] {
            ids.push(
                store
                    .writer
                    .get_or_create_project(ws, name.to_string(), None)
                    .await
                    .expect("project"),
            );
        }
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).expect("wiki");
        let server = AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, ids[0])
            .with_wiki(wiki);
        let service = StreamableHttpService::new(
            move || Ok(server.clone()),
            LocalSessionManager::default().into(),
            StreamableHttpServerConfig::default()
                .with_legacy_session_mode(false)
                .with_json_response(true),
        );
        let router = Router::new()
            .nest_service("/mcp", service)
            .layer(axum::middleware::from_fn(
                |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                    if let Some(user) = req
                        .headers()
                        .get("x-test-user")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned)
                    {
                        req.extensions_mut().insert(ActorContext {
                            user: Some(user),
                            ..ActorContext::default()
                        });
                    }
                    next.run(req).await
                },
            ));
        Self {
            router,
            store,
            ws,
            a: ids[0],
            b: ids[1],
            c: ids[2],
            _tmp: tmp,
        }
    }

    /// Register a Codex session under `native` in `project`, owned by `user`.
    async fn session(&self, project: ProjectId, native: &str, user: Option<&str>) {
        self.session_of(project, native, user, AgentKind::Codex)
            .await;
    }

    async fn session_of(
        &self,
        project: ProjectId,
        native: &str,
        user: Option<&str>,
        agent: AgentKind,
    ) {
        self.store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: SessionId::from_native(native),
                workspace_id: self.ws,
                project_id: project,
                agent_kind: agent,
                cwd: Some("/repo".into()),
                actor_user: user.map(|u| IdentityKey::User(u.into()).storage_key()),
                origin: None,
                lineage: None,
            })
            .await
            .expect("session");
    }

    /// One `tools/call`: `Ok(tool JSON)` or `Err(JSON-RPC error message)`.
    async fn call(&self, caller: Caller, name: &str, args: Value) -> Result<Value, String> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": args },
        });
        let mut req = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream");
        if let Some(session) = caller.session {
            req = req.header("x-memory-actor-session-id", session);
        }
        if let Some(user) = caller.user {
            req = req.header("x-test-user", user);
        }
        let req = req.body(Body::from(body.to_string())).expect("mcp req");
        let resp = self.router.clone().oneshot(req).await.expect("oneshot");
        let bytes = axum::body::to_bytes(resp.into_body(), 4_000_000)
            .await
            .expect("body");
        let text = String::from_utf8(bytes.to_vec()).expect("utf8");
        let v: Value =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("non-JSON: {text}: {e}"));
        if let Some(err) = v.get("error") {
            return Err(err["message"].as_str().unwrap_or_default().to_owned());
        }
        let joined = v
            .pointer("/result/content")
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("missing result.content: {text}"))
            .iter()
            .filter_map(|i| i.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        Ok(serde_json::from_str(&joined)
            .unwrap_or_else(|e| panic!("tool text not JSON: {joined}: {e}")))
    }

    /// Send from project-a to project-b with both coordinates explicit.
    async fn send(&self, caller: Caller, extra: Value) -> Result<Value, String> {
        let mut args = json!({
            "from_workspace": WS, "from_project": SENDER,
            "to_workspace": WS, "to_project": RECIPIENT,
            "body": "work on your branch",
        });
        if let (Some(args), Some(extra)) = (args.as_object_mut(), extra.as_object()) {
            args.extend(extra.clone());
        }
        self.call(caller, "memory_message_send", args).await
    }

    /// Pop from project-b with both coordinates explicit.
    async fn pop(&self, caller: Caller, extra: Value) -> Result<Value, String> {
        let mut args = json!({ "workspace": WS, "project": RECIPIENT });
        if let (Some(args), Some(extra)) = (args.as_object_mut(), extra.as_object()) {
            args.extend(extra.clone());
        }
        self.call(caller, "memory_message_pop", args).await
    }

    async fn pending_in_b(&self) -> u64 {
        self.store
            .reader
            .pending_message_count(self.ws, self.b)
            .await
            .expect("pending count")
    }
}

/// Session B, a sibling session of the same harness in the same project,
/// cannot claim mail addressed to session A: not by queue pop, not by id, not
/// by naming A as its `session_id`, and a static caller that names no session
/// cannot either. Session A then claims it.
#[tokio::test]
async fn another_session_cannot_pop_mail_addressed_to_one_session() {
    let h = Harness::new().await;
    h.session(h.b, SESSION_A, None).await;
    h.session(h.b, SESSION_B, None).await;
    let sent = h
        .send(STATIC, json!({ "to_session": SESSION_A }))
        .await
        .expect("a visible session can be addressed");
    let id = sent["message_id"].as_str().expect("id").to_owned();
    assert_eq!(
        sent["to_session"],
        SessionId::from_native(SESSION_A).to_string()
    );

    for (caller, extra) in [
        (as_session(SESSION_B), json!({})),
        (as_session(SESSION_B), json!({ "message_id": id })),
        (STATIC, json!({})),
        (STATIC, json!({ "message_id": id })),
        (STATIC, json!({ "agent": "codex", "message_id": id })),
    ] {
        let popped = h.pop(caller, extra.clone()).await.expect("pop runs");
        assert!(
            popped["message"].is_null(),
            "{extra} from session {:?} must not claim session A's mail",
            caller.session
        );
    }
    let err = h
        .pop(
            as_session(SESSION_B),
            json!({ "session_id": SESSION_A, "message_id": id }),
        )
        .await
        .expect_err("session B cannot claim as session A");
    assert!(err.contains("different session"), "{err}");
    assert_eq!(h.pending_in_b().await, 1, "nothing was claimed");

    let listed = h
        .call(
            as_session(SESSION_B),
            "memory_message_list",
            json!({ "workspace": WS, "project": RECIPIENT }),
        )
        .await
        .expect("list");
    assert_eq!(
        listed["messages"][0]["to_session"],
        SessionId::from_native(SESSION_A).to_string(),
        "the listing names whose mail it is"
    );

    // Control: shared mail is still claimable by session B.
    h.send(STATIC, json!({ "body": "anyone" }))
        .await
        .expect("shared send");
    let shared = h.pop(as_session(SESSION_B), json!({})).await.expect("pop");
    assert_eq!(shared["message"]["body"], "anyone");
    assert!(shared["message"]["to_session"].is_null());

    // Control: session A claims its own mail by id.
    let own = h
        .pop(as_session(SESSION_A), json!({ "message_id": id }))
        .await
        .expect("pop");
    assert_eq!(own["message"]["id"], id);
    assert_eq!(h.pending_in_b().await, 0);
}

/// A session that does not exist, one registered in another project, and one
/// of another operator are refused with one identical message, and nothing is
/// queued: `to_session` neither broadcasts a typo nor reveals which session
/// ids exist where the sender cannot look.
#[tokio::test]
async fn to_session_refuses_unknown_foreign_and_other_operators_sessions_alike() {
    let h = Harness::new().await;
    h.session(h.c, "codex-elsewhere", None).await;
    h.session(h.b, "bob-session", Some("bob")).await;
    h.session(h.b, "alice-session", Some("alice")).await;
    h.session_of(h.b, "alice-claude", Some("alice"), AgentKind::ClaudeCode)
        .await;
    let alice = Caller {
        session: None,
        user: Some("alice"),
    };

    for target in ["never-registered", "codex-elsewhere", "bob-session"] {
        let err = h
            .send(alice, json!({ "to_session": target }))
            .await
            .expect_err("an address the sender cannot see is refused");
        assert_eq!(
            err, NOT_VISIBLE,
            "{target}: the refusal must not tell absent from hidden"
        );
    }
    let err = h
        .send(
            alice,
            json!({ "to_session": "alice-session", "to_agent": "claude-code" }),
        )
        .await
        .expect_err("a session of another harness than to_agent is refused");
    assert!(err.contains("not to_agent claude-code"), "{err}");
    assert_eq!(h.pending_in_b().await, 0, "no refused send was queued");
    assert_eq!(
        h.store
            .reader
            .list_messages(h.ws, h.a, MessageBox::Outbox, 50)
            .await
            .expect("outbox")
            .len(),
        0
    );

    // Control: the sender's own session in the recipient project, with and
    // without a matching harness.
    for extra in [
        json!({ "to_session": "alice-session" }),
        json!({ "to_session": "alice-session", "to_agent": "codex" }),
    ] {
        h.send(alice, extra).await.expect("a visible session");
    }
    assert_eq!(h.pending_in_b().await, 2);
}

/// An explicitly supplied blank `to_session` is refused on send with nothing
/// queued (#3108), so an unset session id interpolated by a sender cannot turn
/// addressed mail into shared mail any session may claim. Control: omitted and
/// `null` still queue shared mail that a pop naming no session claims.
#[tokio::test]
async fn blank_to_session_is_refused_on_send_and_null_stays_shared() {
    let h = Harness::new().await;
    for blank in ["", "   "] {
        for extra in [
            json!({ "to_session": blank }),
            json!({ "to_session": blank, "broadcast": true }),
        ] {
            let err = h
                .send(STATIC, extra.clone())
                .await
                .expect_err("a blank session address is refused");
            assert!(err.contains("to_session is blank"), "{extra}: {err}");
        }
    }
    assert_eq!(h.pending_in_b().await, 0, "no refused send was queued");

    for extra in [json!({}), json!({ "to_session": null })] {
        let sent = h.send(STATIC, extra).await.expect("shared mail");
        assert!(sent["to_session"].is_null(), "{sent}");
        let popped = h.pop(STATIC, json!({})).await.expect("pop");
        assert_eq!(popped["message"]["id"], sent["message_id"], "{popped}");
    }
}

/// A static client names its session with `session_id`. Another operator
/// cannot claim session-addressed mail by naming that session: its owner
/// filter hides the session, so the pop is refused and the message stays.
#[tokio::test]
async fn a_declared_session_id_is_honoured_only_for_a_session_the_caller_can_see() {
    let h = Harness::new().await;
    h.session(h.b, "alice-session", Some("alice")).await;
    let alice = Caller {
        session: None,
        user: Some("alice"),
    };
    let bob = Caller {
        session: None,
        user: Some("bob"),
    };
    let sent = h
        .send(alice, json!({ "to_session": "alice-session" }))
        .await
        .expect("send");
    let id = sent["message_id"].as_str().expect("id").to_owned();

    for extra in [
        json!({ "session_id": "alice-session" }),
        json!({ "session_id": "alice-session", "message_id": id }),
    ] {
        let err = h
            .pop(bob, extra)
            .await
            .expect_err("bob cannot claim as alice's session");
        assert!(
            err.contains("session_id is not a session you can see"),
            "{err}"
        );
    }
    let empty = h.pop(bob, json!({ "message_id": id })).await.expect("pop");
    assert!(empty["message"].is_null());
    assert_eq!(h.pending_in_b().await, 1);

    // Control: alice's static client names her session and claims it.
    let own = h
        .pop(alice, json!({ "session_id": "alice-session" }))
        .await
        .expect("pop");
    assert_eq!(own["message"]["id"], id);
}

/// `memory_message_send`'s `expires_at` (#2857) is validated like a page's
/// and must be in the future: a bad value is refused and queues nothing. A
/// valid one is echoed and listed; once it passes, the message leaves the
/// listing and a pop by id is refused with `message_expired`.
#[tokio::test]
async fn expires_at_is_validated_listed_and_ends_delivery() {
    let h = Harness::new().await;
    for (raw, reason) in [
        ("someday", "invalid expires_at"),
        ("2999-06-30T12:00:00", "invalid expires_at"),
        ("2020-01-01T00:00:00Z", "must be in the future"),
    ] {
        let error = h
            .send(STATIC, json!({ "expires_at": raw }))
            .await
            .expect_err("a bad expiry is refused");
        assert!(error.contains(reason), "{raw}: {error}");
    }
    assert_eq!(h.pending_in_b().await, 0);

    let sent = h
        .send(STATIC, json!({ "expires_at": "2999-06-30" }))
        .await
        .expect("a future date is accepted");
    assert_eq!(sent["expires_at"], "2999-06-30T23:59:59.999999Z");
    let id = sent["message_id"].as_str().expect("id").to_owned();
    let listed = h
        .call(
            STATIC,
            "memory_message_list",
            json!({ "workspace": WS, "project": RECIPIENT }),
        )
        .await
        .expect("list");
    assert_eq!(listed["messages"][0]["expires_at"], sent["expires_at"]);

    rusqlite::Connection::open(h.store.db_path())
        .expect("db")
        .execute(
            "UPDATE agent_messages SET expires_at = ?1",
            [jiff::Timestamp::now().as_microsecond() - 1],
        )
        .expect("expire");
    let listed = h
        .call(
            STATIC,
            "memory_message_list",
            json!({ "workspace": WS, "project": RECIPIENT }),
        )
        .await
        .expect("list");
    assert_eq!(listed["messages"], json!([]));
    assert_eq!(h.pending_in_b().await, 0);
    let error = h
        .pop(STATIC, json!({ "message_id": id }))
        .await
        .expect_err("an expired message is refused by id");
    assert!(error.contains("message_expired"), "{error}");
    let popped = h.pop(STATIC, json!({})).await.expect("queue pop runs");
    assert!(popped["message"].is_null(), "{popped}");
}

impl Harness {
    /// `memory_message_list` on project-b's inbox with both coordinates.
    async fn list_b(&self, caller: Caller, extra: Value) -> Result<Value, String> {
        let mut args = json!({ "workspace": WS, "project": RECIPIENT });
        if let (Some(args), Some(extra)) = (args.as_object_mut(), extra.as_object()) {
            args.extend(extra.clone());
        }
        self.call(caller, "memory_message_list", args).await
    }
}

fn bodies(listed: &Value) -> Vec<String> {
    listed["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|m| m["body"].as_str().expect("body").to_owned())
        .collect()
}

/// `claimable_only` (#2856): two Codex sessions and a Claude Code session
/// share project-b (invariant #16). Each session-aware caller sees shared
/// mail, its harness's mail and its own session's mail, and nothing addressed
/// to a sibling; a static caller names its harness and session like a pop.
/// The plain listing still shows everything, and the filtered one is echoed.
#[tokio::test]
async fn claimable_only_lists_what_each_session_can_pop() {
    let h = Harness::new().await;
    h.session(h.b, SESSION_A, None).await;
    h.session(h.b, SESSION_B, None).await;
    h.session_of(h.b, "claude-session", None, AgentKind::ClaudeCode)
        .await;
    for (body, extra) in [
        ("shared", json!({})),
        ("codex", json!({ "to_agent": "codex" })),
        ("claude", json!({ "to_agent": "claude-code" })),
        ("for a", json!({ "to_session": SESSION_A })),
        ("for b", json!({ "to_session": SESSION_B })),
    ] {
        let mut extra = extra;
        extra["body"] = json!(body);
        h.send(STATIC, extra).await.expect("send");
    }
    let all = h.list_b(STATIC, json!({})).await.expect("list");
    assert_eq!(bodies(&all).len(), 5);
    assert!(all.get("claimable_only").is_none());

    for (caller, extra, expected) in [
        (
            as_session(SESSION_A),
            json!({}),
            vec!["shared", "codex", "for a"],
        ),
        (
            as_session(SESSION_B),
            json!({}),
            vec!["shared", "codex", "for b"],
        ),
        (
            as_session("claude-session"),
            json!({}),
            vec!["shared", "claude"],
        ),
        (STATIC, json!({}), vec!["shared"]),
        (STATIC, json!({ "agent": "codex" }), vec!["shared", "codex"]),
        (
            STATIC,
            json!({ "session_id": SESSION_B }),
            vec!["shared", "codex", "for b"],
        ),
    ] {
        let mut args = extra.clone();
        args["claimable_only"] = json!(true);
        let listed = h.list_b(caller, args).await.expect("claimable list");
        assert_eq!(listed["claimable_only"], true);
        assert_eq!(bodies(&listed), expected, "{:?} {extra}", caller.session);
    }
}

/// `claimable_only` cannot be turned into a way to read another session's
/// view: a session-aware caller naming a sibling's `session_id` is refused,
/// as is another operator's session, exactly as the pop refuses them; and the
/// filter is inbox-only. Controls: the owner's own view works.
#[tokio::test]
async fn claimable_only_refuses_another_sessions_view() {
    let h = Harness::new().await;
    h.session(h.b, SESSION_A, None).await;
    h.session(h.b, SESSION_B, None).await;
    h.session(h.b, "alice-session", Some("alice")).await;
    h.send(STATIC, json!({ "to_session": SESSION_A }))
        .await
        .expect("send");
    let bob = Caller {
        session: None,
        user: Some("bob"),
    };
    let alice = Caller {
        session: None,
        user: Some("alice"),
    };
    for (caller, extra, reason) in [
        (
            as_session(SESSION_B),
            json!({ "session_id": SESSION_A }),
            "names a different session",
        ),
        (
            bob,
            json!({ "session_id": "alice-session" }),
            "not a session you can see",
        ),
        (STATIC, json!({ "box": "outbox" }), "inbox only"),
    ] {
        let mut args = extra.clone();
        args["claimable_only"] = json!(true);
        let err = h
            .list_b(caller, args)
            .await
            .expect_err("refused like a pop");
        assert!(err.contains(reason), "{extra}: {err}");
    }
    let err = h
        .list_b(STATIC, json!({ "session_id": SESSION_A }))
        .await
        .expect_err("session_id without claimable_only");
    assert!(err.contains("claimable_only"), "{err}");
    let own = h
        .list_b(
            alice,
            json!({ "claimable_only": true, "session_id": "alice-session" }),
        )
        .await
        .expect("alice's own view");
    assert_eq!(own["messages"], json!([]));
    let a_view = h
        .list_b(as_session(SESSION_A), json!({ "claimable_only": true }))
        .await
        .expect("session A's own view");
    assert_eq!(bodies(&a_view), ["work on your branch"]);
}

/// Broadcast mail (#2855) over the MCP transport: two Codex sessions and a
/// Claude Code session share project-b (invariant #16). Each pops the
/// broadcast once, by queue, and a second pop by queue or by id returns
/// nothing; the listing says which sessions already claimed it, and
/// `claimable_only` drops it for them. A caller without a session cannot
/// claim it, a static caller naming a session that already claimed it gets
/// nothing, and `to_session` cannot be combined with it.
#[tokio::test]
async fn broadcast_reaches_each_session_once_over_mcp() {
    let h = Harness::new().await;
    h.session(h.b, SESSION_A, None).await;
    h.session(h.b, SESSION_B, None).await;
    h.session_of(h.b, "claude-session", None, AgentKind::ClaudeCode)
        .await;
    let err = h
        .send(
            STATIC,
            json!({ "broadcast": true, "to_session": SESSION_A }),
        )
        .await
        .expect_err("a broadcast for one session is refused");
    assert!(err.contains("drop to_session or broadcast"), "{err}");
    let sent = h
        .send(STATIC, json!({ "broadcast": true }))
        .await
        .expect("send broadcast");
    assert_eq!(sent["broadcast"], true);
    let id = sent["message_id"].as_str().expect("id").to_owned();

    let none = h.pop(STATIC, json!({})).await.expect("pop runs");
    assert!(none["message"].is_null(), "a claim needs a session: {none}");
    for session in [SESSION_A, SESSION_B, "claude-session"] {
        let me = as_session(session);
        let listed = h.list_b(me, json!({})).await.expect("list");
        assert_eq!(listed["messages"][0]["broadcast"], true, "{listed}");
        assert_eq!(listed["messages"][0]["claimed_by_caller"], false);
        let popped = h.pop(me, json!({})).await.expect("pop");
        assert_eq!(popped["message"]["id"], id.as_str(), "{session}: {popped}");
        assert_eq!(popped["message"]["claimed_by_caller"], true);
        let again = h.pop(me, json!({})).await.expect("pop runs");
        assert!(again["message"].is_null(), "{session}: {again}");
        let by_id = h
            .pop(me, json!({ "message_id": id }))
            .await
            .expect("pop runs");
        assert!(by_id["message"].is_null(), "{session}: {by_id}");
        let listed = h.list_b(me, json!({})).await.expect("list");
        assert_eq!(listed["messages"][0]["claimed_by_caller"], true);
        let claimable = h
            .list_b(me, json!({ "claimable_only": true }))
            .await
            .expect("claimable list");
        assert_eq!(claimable["messages"], json!([]), "{session}");
    }
    let static_a = h
        .pop(STATIC, json!({ "session_id": SESSION_A, "message_id": id }))
        .await
        .expect("pop runs");
    assert!(static_a["message"].is_null(), "{static_a}");
    let plain = h.list_b(STATIC, json!({})).await.expect("list");
    assert!(plain["messages"][0].get("claimed_by_caller").is_none());
    assert_eq!(h.pending_in_b().await, 1, "a broadcast stays pending");
}

/// A session of another project cannot claim a broadcast queued for
/// project-b or learn which sessions claimed it (#2855): naming it as a
/// static `session_id` is refused like any foreign session, and as a
/// session-aware caller it claims as no session at all and gets nothing.
/// Control: a project-b session then claims the untouched broadcast.
#[tokio::test]
async fn another_projects_session_cannot_claim_or_inspect_a_broadcast() {
    let h = Harness::new().await;
    h.session(h.b, SESSION_A, None).await;
    h.session(h.c, "c-session", None).await;
    let sent = h
        .send(STATIC, json!({ "broadcast": true }))
        .await
        .expect("send broadcast");
    let id = sent["message_id"].as_str().expect("id").to_owned();

    for extra in [
        json!({ "session_id": "c-session" }),
        json!({ "session_id": "c-session", "message_id": id }),
    ] {
        let err = h
            .pop(STATIC, extra.clone())
            .await
            .expect_err("a foreign session is refused");
        assert!(err.contains("not a session you can see"), "{extra}: {err}");
    }
    let err = h
        .list_b(
            STATIC,
            json!({ "claimable_only": true, "session_id": "c-session" }),
        )
        .await
        .expect_err("a foreign session's view is refused");
    assert!(err.contains("not a session you can see"), "{err}");
    let outsider = as_session("c-session");
    let popped = h
        .pop(outsider, json!({ "message_id": id }))
        .await
        .expect("pop runs");
    assert!(popped["message"].is_null(), "{popped}");
    let listed = h.list_b(outsider, json!({})).await.expect("list");
    assert!(
        listed["messages"][0].get("claimed_by_caller").is_none(),
        "{listed}"
    );
    let own = h
        .call(
            outsider,
            "memory_message_list",
            json!({ "workspace": WS, "project": ELSEWHERE }),
        )
        .await
        .expect("own inbox");
    assert_eq!(own["messages"], json!([]));

    let popped = h
        .pop(as_session(SESSION_A), json!({ "message_id": id }))
        .await
        .expect("pop");
    assert_eq!(popped["message"]["id"], id.as_str(), "{popped}");
}
