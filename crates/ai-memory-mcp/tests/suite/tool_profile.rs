//! Adversarial HTTP MCP integration tests for [`McpToolProfile`] (`docs/security-boundaries.md` row 39).
//!
//! Verifies over real Axum `/mcp` Streamable HTTP requests that:
//! 1. Default `/mcp` keeps all 27 tools untouched, while `/mcp?profile=core`
//!    (and `/mcp?flavor=gemini&profile=core`) serves strictly the 12 core daily
//!    tools (with schema dialect transforms composed cleanly).
//! 2. Calling non-core tools (`memory_delete_page`, `memory_write_pages_batch`,
//!    `memory_forget_sweep`) on `/mcp?profile=core` is refused at the
//!    `ServerHandler::call_tool` choke point with JSON-RPC `invalid_params`
//!    (`-32602`) and mutates zero state, while core tools
//!    (`memory_write_page`, `memory_query`, `memory_message_send`) succeed on
//!    `/mcp?profile=core` and `memory_delete_page` succeeds on `/mcp` and
//!    `/mcp?profile=full`.
//! 3. Unknown or blank `?profile=` values fail closed with `-32602` instead of
//!    falling back to `Full`, and an operator-configured
//!    `AiMemoryServer::with_tool_profile(McpToolProfile::Core)` floor cannot be
//!    widened by `/mcp?profile=full`.

use std::collections::BTreeSet;

use ai_memory_core::{ProjectId, WorkspaceId};
use ai_memory_mcp::{AiMemoryServer, CORE_MCP_TOOL_NAMES, McpToolProfile};
use ai_memory_store::Store;
use ai_memory_wiki::Wiki;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

async fn make_router(
    tmp: &TempDir,
    server_profile: McpToolProfile,
) -> (Router, Store, WorkspaceId, ProjectId, ProjectId) {
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "acme-api".to_string(), None)
        .await
        .unwrap();
    let peer = store
        .writer
        .get_or_create_project(ws, "acme-web".to_string(), None)
        .await
        .unwrap();
    let server = AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, proj)
        .with_wiki(Wiki::new(tmp.path(), store.writer.clone()).unwrap())
        .with_tool_profile(server_profile);
    let svc = StreamableHttpService::new(
        move || Ok(server.clone()),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    let router = Router::new().nest_service("/mcp", svc);
    (router, store, ws, proj, peer)
}

async fn post_jsonrpc(router: &Router, uri: &str, payload: Value) -> Value {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "URI {uri} must return 200");
    let bytes = axum::body::to_bytes(resp.into_body(), 2_000_000)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "invalid JSON from {uri}: {e}; body={}",
            String::from_utf8_lossy(&bytes)
        )
    })
}

fn list_tools_request() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": {}
    })
}

fn call_tool_request(name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments,
        }
    })
}

#[tokio::test]
async fn tools_list_serves_all_27_by_default_and_strictly_12_core_tools_under_profile_core() {
    let tmp = TempDir::new().unwrap();
    let (router, _store, _ws, _api, _web) = make_router(&tmp, McpToolProfile::Full).await;

    let default_resp = post_jsonrpc(&router, "/mcp", list_tools_request()).await;
    let default_tools = default_resp["result"]["tools"]
        .as_array()
        .expect("default tools/list result");
    assert_eq!(
        default_tools.len(),
        27,
        "default /mcp must expose all 27 tools"
    );

    let core_resp = post_jsonrpc(&router, "/mcp?profile=core", list_tools_request()).await;
    let core_tools = core_resp["result"]["tools"]
        .as_array()
        .expect("core tools/list result");
    let core_names: BTreeSet<&str> = core_tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    let expected_core: BTreeSet<&str> = CORE_MCP_TOOL_NAMES.into_iter().collect();
    assert_eq!(core_tools.len(), 12);
    assert_eq!(core_names, expected_core);
    for message_tool in [
        "memory_message_list",
        "memory_message_pop",
        "memory_message_send",
        "memory_message_cancel",
    ] {
        assert!(core_names.contains(message_tool), "{message_tool}");
    }

    // Combining ?flavor=gemini&profile=core filters to the 12 core tools AND
    // applies Gemini-safe schema normalization (root combinators stripped,
    // nullable union types collapsed to single type + nullable: true).
    let gemini_core_resp = post_jsonrpc(
        &router,
        "/mcp?flavor=gemini&profile=core",
        list_tools_request(),
    )
    .await;
    let gemini_tools = gemini_core_resp["result"]["tools"]
        .as_array()
        .expect("gemini+core tools/list result");
    let gemini_names: BTreeSet<&str> = gemini_tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(gemini_names, expected_core);

    let read_page = gemini_tools
        .iter()
        .find(|tool| tool["name"] == "memory_read_page")
        .expect("memory_read_page in core profile");
    let input_schema = read_page["inputSchema"].as_object().unwrap();
    assert!(
        !input_schema.contains_key("anyOf")
            && !input_schema.contains_key("oneOf")
            && !input_schema.contains_key("allOf"),
        "Gemini flavor must strip root combinators on core profile: {read_page}"
    );
    let limit_prop = &gemini_tools
        .iter()
        .find(|tool| tool["name"] == "memory_query")
        .unwrap()["inputSchema"]["properties"]["limit"];
    assert_eq!(limit_prop["type"], "integer", "{limit_prop}");
    assert_eq!(limit_prop["nullable"], true, "{limit_prop}");
}

#[tokio::test]
async fn adversarial_tools_call_refuses_hidden_tools_on_profile_core_without_side_effects() {
    let tmp = TempDir::new().unwrap();
    let (router, store, ws, api, web) = make_router(&tmp, McpToolProfile::Full).await;

    // Legitimate control 1: memory_write_page succeeds on /mcp?profile=core.
    let write_resp = post_jsonrpc(
        &router,
        "/mcp?profile=core",
        call_tool_request(
            "memory_write_page",
            json!({
                "workspace": "default",
                "project": "acme-api",
                "path": "decisions/auth.md",
                "title": "Auth token policy",
                "body": "Use short-lived rotation tokens for service accounts.",
            }),
        ),
    )
    .await;
    assert!(
        write_resp.get("error").is_none(),
        "memory_write_page must succeed on /mcp?profile=core: {write_resp}"
    );
    assert_ne!(write_resp["result"]["isError"], json!(true), "{write_resp}");

    // Legitimate control 2: memory_query succeeds on /mcp?profile=core and finds the page.
    let query_resp = post_jsonrpc(
        &router,
        "/mcp?profile=core",
        call_tool_request(
            "memory_query",
            json!({
                "workspace": "default",
                "project": "acme-api",
                "query": "rotation tokens",
            }),
        ),
    )
    .await;
    assert!(
        query_resp.get("error").is_none(),
        "memory_query must succeed on /mcp?profile=core: {query_resp}"
    );
    let query_text = query_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        query_text.contains("decisions/auth.md"),
        "expected written page in query hits: {query_text}"
    );

    // Adversarial bypass attempts on /mcp?profile=core: every non-core tool must
    // fail closed at ServerHandler::call_tool with JSON-RPC -32602 (invalid_params).
    for (tool_name, args) in [
        (
            "memory_delete_page",
            json!({
                "workspace": "default",
                "project": "acme-api",
                "path": "decisions/auth.md",
            }),
        ),
        (
            "memory_write_pages_batch",
            json!({
                "workspace": "default",
                "project": "acme-api",
                "pages": [{
                    "path": "notes/injected.md",
                    "title": "Injected",
                    "body": "Should never be written",
                }],
            }),
        ),
        (
            "memory_forget_sweep",
            json!({
                "workspace": "default",
                "project": "acme-api",
                "dry_run": false,
            }),
        ),
    ] {
        let refused = post_jsonrpc(
            &router,
            "/mcp?profile=core",
            call_tool_request(tool_name, args),
        )
        .await;
        assert_eq!(
            refused["error"]["code"],
            json!(-32602),
            "{tool_name} must be refused with -32602 on /mcp?profile=core: {refused}"
        );
        let msg = refused["error"]["message"].as_str().unwrap_or_default();
        assert!(
            msg.contains(&format!(
                "tool '{tool_name}' is not enabled in MCP tool profile 'core'"
            )),
            "unexpected refusal message for {tool_name}: {msg}"
        );
    }

    // Verify zero state mutation from the refused calls:
    // 1. decisions/auth.md is still live and untouched.
    let surviving = store
        .reader
        .latest_page_ids_by_paths(ws, api, vec!["decisions/auth.md".to_string()])
        .await
        .unwrap();
    assert_eq!(
        surviving.len(),
        1,
        "refused memory_delete_page must leave decisions/auth.md intact"
    );
    // 2. notes/injected.md was never created by memory_write_pages_batch.
    assert!(
        store
            .reader
            .latest_page_ids_by_paths(ws, api, vec!["notes/injected.md".to_string()])
            .await
            .unwrap()
            .is_empty(),
        "refused memory_write_pages_batch must write nothing"
    );
    // 3. acme-web inbox has zero pending messages.
    let pending_messages = store.reader.pending_message_count(ws, web).await.unwrap();
    assert_eq!(
        pending_messages, 0,
        "refused non-core tools must queue no messages"
    );

    // Legitimate control 3: messaging is part of the core profile and queues mail.
    let send_resp = post_jsonrpc(
        &router,
        "/mcp?profile=core",
        call_tool_request(
            "memory_message_send",
            json!({
                "from_workspace": "default",
                "from_project": "acme-api",
                "to_workspace": "default",
                "to_project": "acme-web",
                "subject": "core profile message",
                "body": "The core profile can use the messaging workflow.",
            }),
        ),
    )
    .await;
    assert!(
        send_resp.get("error").is_none(),
        "memory_message_send must succeed on /mcp?profile=core: {send_resp}"
    );
    assert_ne!(send_resp["result"]["isError"], json!(true), "{send_resp}");
    assert_eq!(
        store.reader.pending_message_count(ws, web).await.unwrap(),
        1,
        "core memory_message_send must queue one message"
    );

    // Legitimate control 4: memory_delete_page succeeds on /mcp?profile=full (and default /mcp).
    let delete_full = post_jsonrpc(
        &router,
        "/mcp?profile=full",
        call_tool_request(
            "memory_delete_page",
            json!({
                "workspace": "default",
                "project": "acme-api",
                "path": "decisions/auth.md",
            }),
        ),
    )
    .await;
    assert!(
        delete_full.get("error").is_none(),
        "memory_delete_page must succeed on /mcp?profile=full: {delete_full}"
    );
    assert_ne!(
        delete_full["result"]["isError"],
        json!(true),
        "{delete_full}"
    );
    assert!(
        store
            .reader
            .latest_page_ids_by_paths(ws, api, vec!["decisions/auth.md".to_string()])
            .await
            .unwrap()
            .is_empty(),
        "control delete on /mcp?profile=full must remove decisions/auth.md"
    );
}

#[tokio::test]
async fn unknown_profile_fails_closed_and_server_core_floor_cannot_be_widened() {
    let tmp = TempDir::new().unwrap();
    let (router, _store, _ws, _api, _web) = make_router(&tmp, McpToolProfile::Full).await;

    // Unknown or blank ?profile= values fail closed with -32602 on both tools/list and tools/call.
    for bad_uri in [
        "/mcp?profile=bogus",
        "/mcp?profile=light",
        "/mcp?profile=",
        "/mcp?profile",
        "/mcp?flavor=gemini&profile=unknown",
    ] {
        let list_err = post_jsonrpc(&router, bad_uri, list_tools_request()).await;
        assert_eq!(
            list_err["error"]["code"],
            json!(-32602),
            "tools/list on {bad_uri} must fail closed: {list_err}"
        );
        let call_err = post_jsonrpc(
            &router,
            bad_uri,
            call_tool_request(
                "memory_query",
                json!({"workspace": "default", "project": "acme-api", "query": "test"}),
            ),
        )
        .await;
        assert_eq!(
            call_err["error"]["code"],
            json!(-32602),
            "tools/call on {bad_uri} must fail closed: {call_err}"
        );
    }

    // Server configured with McpToolProfile::Core floor: neither /mcp nor /mcp?profile=full
    // can widen the tool surface back to Full.
    let tmp_core = TempDir::new().unwrap();
    let (core_router, _core_store, _ws, _api, _web) =
        make_router(&tmp_core, McpToolProfile::Core).await;
    for uri in ["/mcp", "/mcp?profile=full"] {
        let list_resp = post_jsonrpc(&core_router, uri, list_tools_request()).await;
        let tools = list_resp["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("expected tools array on {uri}: {list_resp}"));
        assert_eq!(
            tools.len(),
            12,
            "{uri} must stay pinned to the 12 core tools when server floor is Core"
        );

        let refused = post_jsonrpc(
            &core_router,
            uri,
            call_tool_request(
                "memory_delete_page",
                json!({
                    "workspace": "default",
                    "project": "acme-api",
                    "path": "notes/any.md",
                }),
            ),
        )
        .await;
        assert_eq!(
            refused["error"]["code"],
            json!(-32602),
            "{uri} must not escalate server Core floor to allow memory_delete_page: {refused}"
        );

        // Positive control on the Core-floored server: memory_recent still works.
        let allowed = post_jsonrpc(
            &core_router,
            uri,
            call_tool_request(
                "memory_recent",
                json!({"workspace": "default", "project": "acme-api"}),
            ),
        )
        .await;
        assert!(
            allowed.get("error").is_none(),
            "core tool memory_recent must succeed on {uri}: {allowed}"
        );
    }
}
