//! The user-facing MCP surface for cross-project agent messaging (V64).
//!
//! The store layer is pinned in `ai-memory-store`'s `agent_messages.rs`; what is
//! untested there is the four tools an agent actually calls —
//! `memory_message_send`, `memory_message_list`, `memory_message_pop`, and
//! `memory_message_cancel` — driven through the real `tools/call` JSON-RPC path
//! and asserted on the user-visible JSON they return. These are the surfaces
//! `docs/agent-messaging.md` documents, so the behaviours pinned here are the
//! ones a Kimi-in-A → Claude-in-B round trip depends on: a message crosses the
//! per-project isolation boundary on purpose, so it is visible only in the
//! recipient's inbox and the sender's outbox; it pops exactly once; and the
//! sender can retract it while the recipient cannot cancel someone else's send.
//!
//! The harness mounts the production `AiMemoryServer` over the same
//! Streamable-HTTP transport `handoff_identity.rs` uses, with no auth layer
//! (the local/stdio shape), and drives every scope explicitly the way a static
//! MCP client does — so `to_*`/`from_*`/`workspace`+`project` are the exact
//! arguments an agent sends.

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
const A: &str = "project-a";
const B: &str = "project-b";
const C: &str = "project-c";

struct Harness {
    router: Router,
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

/// A server over a temp store/wiki with three sibling projects in one
/// workspace: `project-a` (the baked "current project"), `project-b`, and
/// `project-c`. All three must already exist, because sends and reads resolve
/// scope through the no-create lookup.
async fn harness() -> Harness {
    let tmp = TempDir::new().expect("tempdir");
    let store = Store::open(tmp.path()).expect("store");
    let ws = store.writer.get_or_create_workspace(WS).await.expect("ws");
    let baked = store
        .writer
        .get_or_create_project(ws, A.to_string(), None)
        .await
        .expect("project-a");
    for name in [B, C] {
        store
            .writer
            .get_or_create_project(ws, name.to_string(), None)
            .await
            .expect("sibling project");
    }
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).expect("wiki");
    let server =
        AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, baked).with_wiki(wiki);
    Harness {
        router: mount(server),
        _tmp: tmp,
    }
}

/// Drive one real `tools/call` and return the parsed tool JSON payload.
async fn call(router: &Router, name: &str, arguments: Value) -> Value {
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
        .body(Body::from(body.to_string()))
        .expect("mcp req");
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let bytes = axum::body::to_bytes(resp.into_body(), 4_000_000)
        .await
        .expect("body");
    let text = String::from_utf8(bytes.to_vec()).expect("utf8");
    let v: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("non-JSON: {text}: {e}"));
    if let Some(err) = v.get("error") {
        panic!("JSON-RPC error: {err}\nfull: {text}");
    }
    let joined = v
        .pointer("/result/content")
        .and_then(|c| c.as_array())
        .unwrap_or_else(|| panic!("missing result.content: {text}"))
        .iter()
        .filter_map(|i| i.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_str(&joined).unwrap_or_else(|e| panic!("tool text not JSON: {joined}: {e}"))
}

/// Drive a real call without unwrapping a JSON-RPC error.
async fn call_rpc(router: &Router, name: &str, arguments: Value) -> Value {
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
        .body(Body::from(body.to_string()))
        .expect("mcp req");
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let bytes = axum::body::to_bytes(resp.into_body(), 4_000_000)
        .await
        .expect("body");
    serde_json::from_slice(&bytes).expect("JSON-RPC response")
}

/// `memory_message_send` from `project-a` to `project-b`, returning the new id.
async fn send(router: &Router, subject: &str, body: &str) -> String {
    let sent = call(
        router,
        "memory_message_send",
        json!({
            "from_workspace": WS,
            "from_project": A,
            "to_workspace": WS,
            "to_project": B,
            "subject": subject,
            "body": body,
        }),
    )
    .await;
    sent.get("message_id")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("send returned no message_id: {sent}"))
        .to_string()
}

#[tokio::test]
async fn measured_send_requires_evidence_but_inferred_does_not() {
    let h = harness().await;
    let refused = call_rpc(
        &h.router,
        "memory_message_send",
        json!({
            "from_workspace": WS,
            "from_project": A,
            "to_workspace": WS,
            "to_project": B,
            "body": "the benchmark improved",
            "nature": "measured",
            "evidence": "   ",
        }),
    )
    .await;
    assert!(
        refused.to_string().contains("evidence_required"),
        "{refused}"
    );
    assert!(list(&h.router, B, "inbox").await.is_empty());

    call(
        &h.router,
        "memory_message_send",
        json!({
            "from_workspace": WS,
            "from_project": A,
            "to_workspace": WS,
            "to_project": B,
            "body": "the lock probably expired",
            "nature": "inferred",
        }),
    )
    .await;
    let inbox = list(&h.router, B, "inbox").await;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0]["nature"], "inferred");
    assert_eq!(inbox[0]["evidence"], Value::Null);
}

/// `intent` (#2986) is the sender's declaration: the two values round-trip
/// through list and pop, an omitted one reads `null`, and anything else is
/// refused with nothing queued.
#[tokio::test]
async fn sender_declared_intent_round_trips_and_unknown_values_are_refused() {
    let h = harness().await;
    let refused = call_rpc(
        &h.router,
        "memory_message_send",
        json!({
            "from_workspace": WS,
            "from_project": A,
            "to_workspace": WS,
            "to_project": B,
            "body": "maybe do this",
            "intent": "urgent",
        }),
    )
    .await;
    let refusal = refused.to_string();
    assert!(
        refusal.contains("action_requested") && refusal.contains("information"),
        "the refusal must name the accepted values: {refused}"
    );
    assert!(list(&h.router, B, "inbox").await.is_empty());

    for (body, intent) in [
        ("please rerun the tests", json!("action_requested")),
        ("tests passed", json!("information")),
    ] {
        call(
            &h.router,
            "memory_message_send",
            json!({
                "from_workspace": WS,
                "from_project": A,
                "to_workspace": WS,
                "to_project": B,
                "body": body,
                "intent": intent,
            }),
        )
        .await;
    }
    send(&h.router, "plain", "no intent").await;

    let inbox = list(&h.router, B, "inbox").await;
    let intents: Vec<&Value> = inbox.iter().map(|m| &m["intent"]).collect();
    assert_eq!(
        intents,
        [
            &json!("action_requested"),
            &json!("information"),
            &Value::Null
        ]
    );
    let popped = call(
        &h.router,
        "memory_message_pop",
        json!({ "workspace": WS, "project": B }),
    )
    .await;
    assert_eq!(popped["message"]["intent"], "action_requested");
}

/// The messages array from a `memory_message_list` for `workspace/project`.
async fn list(router: &Router, project: &str, mailbox: &str) -> Vec<Value> {
    let listed = call(
        router,
        "memory_message_list",
        json!({ "workspace": WS, "project": project, "box": mailbox }),
    )
    .await;
    listed
        .get("messages")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("list returned no messages array: {listed}"))
        .clone()
}

/// The full end-to-end round trip through the tools: A sends to B, only B's
/// inbox (and A's outbox) shows it, B pops it exactly once, and a second pop
/// finds nothing.
#[tokio::test]
async fn send_list_pop_delivers_to_recipient_exactly_once() {
    let h = harness().await;
    let body = "Add a /v1/export endpoint that streams NDJSON.";
    let id = send(&h.router, "export endpoint", body).await;

    // B's inbox shows exactly the one message, with the sent content and id.
    let inbox = list(&h.router, B, "inbox").await;
    assert_eq!(
        inbox.len(),
        1,
        "B's inbox must show exactly the sent message"
    );
    assert_eq!(inbox[0]["id"].as_str(), Some(id.as_str()));
    assert_eq!(inbox[0]["body"].as_str(), Some(body));
    assert_eq!(inbox[0]["subject"].as_str(), Some("export endpoint"));
    assert_eq!(inbox[0]["state"].as_str(), Some("pending"));

    // Recipient-only visibility: neither the sender's inbox nor an unrelated
    // third project sees mail addressed to B.
    assert!(
        list(&h.router, A, "inbox").await.is_empty(),
        "the sender must not see its own outbound mail in its inbox"
    );
    assert!(
        list(&h.router, C, "inbox").await.is_empty(),
        "an unrelated project must not see mail addressed to B"
    );

    // The sender does see it in its OUTBOX (it is what A can still cancel).
    let outbox = list(&h.router, A, "outbox").await;
    assert_eq!(outbox.len(), 1, "A's outbox must show the message it sent");
    assert_eq!(outbox[0]["id"].as_str(), Some(id.as_str()));

    // B pops it exactly once: the body comes back fenced with a security notice.
    let popped = call(
        &h.router,
        "memory_message_pop",
        json!({ "workspace": WS, "project": B }),
    )
    .await;
    assert_eq!(popped["message"]["id"].as_str(), Some(id.as_str()));
    assert_eq!(popped["message"]["body"].as_str(), Some(body));
    assert_eq!(
        popped["message"]["state"].as_str(),
        Some("claimed"),
        "a popped message is marked claimed: {popped}"
    );
    assert!(
        popped["security_notice"].as_str().is_some(),
        "pop must carry the untrusted-input security notice: {popped}"
    );

    // Claim-once: the inbox is empty and a second pop returns nothing.
    assert!(
        list(&h.router, B, "inbox").await.is_empty(),
        "the inbox must be empty once the message is claimed"
    );
    let again = call(
        &h.router,
        "memory_message_pop",
        json!({ "workspace": WS, "project": B }),
    )
    .await;
    assert_eq!(
        again["message"],
        Value::Null,
        "a claimed message must not be poppable again: {again}"
    );
}

/// A non-recipient project cannot pop mail addressed to B: its own inbox pop
/// returns nothing and B's message stays pending and claimable.
#[tokio::test]
async fn a_non_recipient_cannot_pop_the_recipients_mail() {
    let h = harness().await;
    let id = send(&h.router, "for B only", "for B only").await;

    // C pops from its own (empty) inbox — it cannot reach B's mail.
    let c_pop = call(
        &h.router,
        "memory_message_pop",
        json!({ "workspace": WS, "project": C }),
    )
    .await;
    assert_eq!(
        c_pop["message"],
        Value::Null,
        "C must not be able to pop mail addressed to B: {c_pop}"
    );

    // B's message is untouched and still deliverable to B.
    let b_pop = call(
        &h.router,
        "memory_message_pop",
        json!({ "workspace": WS, "project": B }),
    )
    .await;
    assert_eq!(b_pop["message"]["id"].as_str(), Some(id.as_str()));
}

/// The sender retracts a pending message through `memory_message_cancel`; once
/// cancelled the recipient can no longer pop it.
#[tokio::test]
async fn sender_can_cancel_a_pending_message() {
    let h = harness().await;
    let id = send(&h.router, "never mind", "never mind soon").await;

    let cancelled = call(
        &h.router,
        "memory_message_cancel",
        json!({ "workspace": WS, "project": A, "message_id": id }),
    )
    .await;
    assert_eq!(
        cancelled["cancelled"].as_u64(),
        Some(1),
        "the sender must cancel exactly its one pending message: {cancelled}"
    );

    assert!(
        list(&h.router, B, "inbox").await.is_empty(),
        "a cancelled message must leave the recipient inbox"
    );
    let popped = call(
        &h.router,
        "memory_message_pop",
        json!({ "workspace": WS, "project": B }),
    )
    .await;
    assert_eq!(
        popped["message"],
        Value::Null,
        "a cancelled message must not be deliverable: {popped}"
    );
}

async fn assert_blank_message_id_preserves_mail(tool: &str, project: &str) {
    let h = harness().await;
    let first = send(&h.router, "first", "first request").await;
    let second = send(&h.router, "second", "second request").await;
    let pending = list(&h.router, B, "inbox").await;
    assert_eq!(pending.len(), 2);

    for message_id in ["", " \t\n ", "not-a-uuid"] {
        let refused = call_rpc(
            &h.router,
            tool,
            json!({ "workspace": WS, "project": project, "message_id": message_id }),
        )
        .await;
        assert_eq!(refused["error"]["code"], -32602, "{refused}");
        assert!(
            refused["error"]["message"]
                .as_str()
                .unwrap()
                .contains("invalid message_id"),
            "{refused}"
        );
        assert_eq!(list(&h.router, B, "inbox").await, pending);
    }

    // A padded UUID still selects the second message, not the oldest one.
    let selected = call(
        &h.router,
        tool,
        json!({ "workspace": WS, "project": project, "message_id": format!(" {second}\n") }),
    )
    .await;
    if tool == "memory_message_pop" {
        assert_eq!(selected["message"]["id"], second);
    } else {
        assert_eq!(selected["cancelled"], 1);
    }
    let remaining = list(&h.router, B, "inbox").await;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["id"], first);

    let omitted = call(
        &h.router,
        tool,
        json!({ "workspace": WS, "project": project }),
    )
    .await;
    if tool == "memory_message_pop" {
        assert_eq!(omitted["message"]["id"], first);
    } else {
        assert_eq!(omitted["cancelled"], 1);
    }
    assert!(list(&h.router, B, "inbox").await.is_empty());
}

#[tokio::test]
async fn blank_message_pop_id_preserves_pending_mail() {
    assert_blank_message_id_preserves_mail("memory_message_pop", B).await;
}

#[tokio::test]
async fn blank_message_cancel_id_preserves_pending_mail() {
    assert_blank_message_id_preserves_mail("memory_message_cancel", A).await;
}

/// Cancel is scoped to the SENDER coordinate: the recipient calling cancel from
/// its own project clears nothing and the message it received survives — the
/// tool-surface mirror of the store's `recipient_cannot_cancel_the_senders_outbox`.
#[tokio::test]
async fn recipient_cannot_cancel_the_senders_message() {
    let h = harness().await;
    let id = send(&h.router, "do the work", "do the work").await;

    // B cancels scoped to its own project: it has no outbox mail, so nothing
    // is cancelled and A's message to B survives.
    let cancelled = call(
        &h.router,
        "memory_message_cancel",
        json!({ "workspace": WS, "project": B }),
    )
    .await;
    assert_eq!(
        cancelled["cancelled"].as_u64(),
        Some(0),
        "the recipient cancelling its own outbox must touch nothing: {cancelled}"
    );

    // The message is still there and still poppable by B.
    let inbox = list(&h.router, B, "inbox").await;
    assert_eq!(
        inbox.len(),
        1,
        "A's message must survive B's cancel attempt"
    );
    let popped = call(
        &h.router,
        "memory_message_pop",
        json!({ "workspace": WS, "project": B }),
    )
    .await;
    assert_eq!(popped["message"]["id"].as_str(), Some(id.as_str()));
}

/// Measured evidence within the 1 000-character budget (including multibyte UTF-8)
/// and the character-cap notice added for oversized inputs must survive the store
/// boundary intact (#2283).
#[tokio::test]
async fn measured_evidence_within_char_budget_and_truncation_marker_survive() {
    let h = harness().await;
    let multibyte = format!("{} END", "界".repeat(500));
    assert_eq!(multibyte.chars().count(), 504);
    assert!(multibyte.len() > 1_000);

    let sent_multibyte = call(
        &h.router,
        "memory_message_send",
        json!({
            "from_workspace": WS,
            "from_project": A,
            "to_workspace": WS,
            "to_project": B,
            "body": "benchmark result",
            "nature": "measured",
            "evidence": multibyte,
        }),
    )
    .await;
    let multibyte_id = sent_multibyte["message_id"].as_str().unwrap().to_string();

    let oversized = "e".repeat(1_500);
    let sent_oversized = call(
        &h.router,
        "memory_message_send",
        json!({
            "from_workspace": WS,
            "from_project": A,
            "to_workspace": WS,
            "to_project": B,
            "body": "long evidence result",
            "nature": "measured",
            "evidence": oversized,
        }),
    )
    .await;
    let oversized_id = sent_oversized["message_id"].as_str().unwrap().to_string();

    let inbox = list(&h.router, B, "inbox").await;
    let stored_multibyte = inbox
        .iter()
        .find(|m| m["id"].as_str() == Some(multibyte_id.as_str()))
        .unwrap();
    assert_eq!(
        stored_multibyte["evidence"].as_str(),
        Some(multibyte.as_str())
    );

    let stored_oversized = inbox
        .iter()
        .find(|m| m["id"].as_str() == Some(oversized_id.as_str()))
        .unwrap();
    let expected = format!(
        "{}\n[message evidence truncated; 500 chars omitted]",
        "e".repeat(1_000)
    );
    assert_eq!(
        stored_oversized["evidence"].as_str(),
        Some(expected.as_str())
    );
}

/// An explicitly supplied blank `to_environment` is refused on send with
/// nothing queued (#3045), so an unset machine name interpolated by a sender
/// cannot turn addressed mail into shared mail any client may claim. Control:
/// omitted and `null` still queue shared mail a pop without a label claims.
#[tokio::test]
async fn blank_to_environment_is_refused_on_send_and_null_stays_shared() {
    let h = harness().await;
    for blank in ["", "   "] {
        let refused = call_rpc(
            &h.router,
            "memory_message_send",
            json!({
                "from_workspace": WS, "from_project": A,
                "to_workspace": WS, "to_project": B,
                "body": "x", "to_environment": blank,
            }),
        )
        .await;
        assert!(
            refused
                .to_string()
                .contains("to_environment: invalid environment label"),
            "{blank:?}: {refused}"
        );
    }
    assert!(list(&h.router, B, "inbox").await.is_empty());

    for shared in [None, Some(Value::Null)] {
        let mut args = json!({
            "from_workspace": WS, "from_project": A,
            "to_workspace": WS, "to_project": B, "body": "shared",
        });
        if let Some(value) = shared {
            args["to_environment"] = value;
        }
        let sent = call(&h.router, "memory_message_send", args).await;
        assert!(sent["to_environment"].is_null(), "{sent}");
        let popped = call(
            &h.router,
            "memory_message_pop",
            json!({ "workspace": WS, "project": B }),
        )
        .await;
        assert_eq!(popped["message"]["id"], sent["message_id"], "{popped}");
    }
}

/// `to_environment` (#3008) routes inside the recipient inbox: a pop that
/// declares no `environment`, or another one, gets nothing by queue or by id,
/// and `claimable_only` leaves the message out for it; a pop naming another
/// project's inbox with the right label gets nothing either. A malformed
/// label is refused on send and on pop, with nothing queued. Controls: the
/// plain listing shows the address, and a pop declaring the label claims the
/// message exactly once.
#[tokio::test]
async fn environment_addressed_mail_pops_only_for_the_declared_label() {
    let h = harness().await;
    for bad in ["Laptop", "has space", "-x"] {
        let refused = call_rpc(
            &h.router,
            "memory_message_send",
            json!({
                "from_workspace": WS, "from_project": A,
                "to_workspace": WS, "to_project": B,
                "body": "x", "to_environment": bad,
            }),
        )
        .await;
        assert!(
            refused.to_string().contains("lowercase letters"),
            "{bad}: {refused}"
        );
    }
    assert!(list(&h.router, B, "inbox").await.is_empty());

    let sent = call(
        &h.router,
        "memory_message_send",
        json!({
            "from_workspace": WS, "from_project": A,
            "to_workspace": WS, "to_project": B,
            "body": "rebuild the cache on the laptop", "to_environment": "laptop",
        }),
    )
    .await;
    assert_eq!(sent["to_environment"], "laptop");
    let id = sent["message_id"].as_str().unwrap().to_owned();
    let inbox = list(&h.router, B, "inbox").await;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0]["to_environment"], "laptop");

    let refused = call_rpc(
        &h.router,
        "memory_message_pop",
        json!({ "workspace": WS, "project": B, "environment": "LAPTOP" }),
    )
    .await;
    assert!(
        refused.to_string().contains("lowercase letters"),
        "{refused}"
    );

    for environment in [Value::Null, json!("desk")] {
        for by_id in [Value::Null, json!(id)] {
            let mut args = json!({ "workspace": WS, "project": B });
            if !environment.is_null() {
                args["environment"] = environment.clone();
            }
            if !by_id.is_null() {
                args["message_id"] = by_id.clone();
            }
            let popped = call(&h.router, "memory_message_pop", args).await;
            assert!(
                popped["message"].is_null(),
                "{environment} / {by_id} claimed laptop mail: {popped}"
            );
        }
        let mut args = json!({ "workspace": WS, "project": B, "claimable_only": true });
        if !environment.is_null() {
            args["environment"] = environment.clone();
        }
        let view = call(&h.router, "memory_message_list", args).await;
        assert_eq!(view["messages"], json!([]), "{environment}: {view}");
    }
    // Another project's inbox, the right label, the exact id: nothing.
    let foreign = call(
        &h.router,
        "memory_message_pop",
        json!({ "workspace": WS, "project": C, "environment": "laptop", "message_id": id }),
    )
    .await;
    assert!(foreign["message"].is_null(), "{foreign}");
    let refused = call_rpc(
        &h.router,
        "memory_message_list",
        json!({ "workspace": WS, "project": B, "environment": "laptop" }),
    )
    .await;
    assert!(
        refused.to_string().contains("claimable_only"),
        "environment without claimable_only must be refused: {refused}"
    );

    let view = call(
        &h.router,
        "memory_message_list",
        json!({ "workspace": WS, "project": B, "claimable_only": true, "environment": "laptop" }),
    )
    .await;
    assert_eq!(view["messages"][0]["id"], json!(id));
    let popped = call(
        &h.router,
        "memory_message_pop",
        json!({ "workspace": WS, "project": B, "environment": "laptop" }),
    )
    .await;
    assert_eq!(popped["message"]["id"], json!(id));
    assert_eq!(popped["message"]["to_environment"], "laptop");
    let again = call(
        &h.router,
        "memory_message_pop",
        json!({ "workspace": WS, "project": B, "environment": "laptop", "message_id": id }),
    )
    .await;
    assert!(again["message"].is_null(), "claimed exactly once: {again}");
}
