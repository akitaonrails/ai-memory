//! Which client `/admin/activity/by-client` books a tool call to, per
//! Streamable HTTP mode and protocol era (#3153).
//!
//! rmcp serves a stateless request without a handshake and hands the handler
//! a stand-in `peer_info` whose `clientInfo` is the SDK's own build identity
//! (`rmcp`). Booking that name would file every stateless call under the
//! server's SDK. The label must come from the request where it carries one
//! (the 2026-07-28 `_meta` client info), from the handshake on a stateful
//! session, and otherwise fall back to the authenticated proxy's agent label
//! and then `unknown`, as `docs/users.md` describes.

use ai_memory_core::ActorContext;
use ai_memory_mcp::{AdminState, AiMemoryServer, BootstrapGate, admin_router};
use ai_memory_store::{DecayParams, Store};
use ai_memory_wiki::Wiki;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const LEGACY_VERSION: &str = "2025-06-18";
const LEGACY_INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"example-client","version":"1.0"}}}"#;
const INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#;
const LEGACY_STATUS: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_status","arguments":{}}}"#;
const MODERN_STATUS: &str = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memory_status","arguments":{},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"modern-client","version":"2.0"}}}}"#;
/// A 2026-07-28 call without the optional client-info key.
const MODERN_STATUS_ANONYMOUS: &str = r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"memory_status","arguments":{},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#;

struct Harness {
    _tmp: TempDir,
    _store: Store,
    server: AiMemoryServer,
    router: Router,
}

async fn harness(stateful: bool) -> Harness {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch".to_string(), None)
        .await
        .unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
    let server = AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, proj)
        .with_wiki(wiki.clone());
    let served = server.clone();
    // The exact wiring `serve.rs` uses for each mode.
    let mcp = StreamableHttpService::new(
        move || Ok(served.clone()),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(stateful)
            .with_json_response(!stateful),
    );
    let admin = admin_router(AdminState {
        compact_jobs: Default::default(),
        ingest_metrics: std::sync::Arc::new(ai_memory_core::IngestMetrics::default()),
        mcp_metrics: server.mcp_metrics(),
        writer: store.writer.clone(),
        reader: store.reader.clone(),
        wiki,
        llm_providers: ai_memory_llm::LlmProviders::default(),
        auto_improve_require_approval: false,
        auto_improve_require_approval_prefixes: Vec::new(),
        auto_improve_review_config: Default::default(),
        embedder: None,
        provider_health: ai_memory_llm::ProviderHealth::default(),
        decay_params: DecayParams::default(),
        contradiction_band_min: ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
        contradiction_band_max: ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
        data_dir: tmp.path().to_path_buf(),
        db_path: store.db_path().to_path_buf(),
        bind: "127.0.0.1:49374".to_string(),
        home_dir: None,
        bootstrap_gate: BootstrapGate::default(),
        token_pepper: None,
        active_project: ai_memory_core::ActiveProject::new(),
        scope_invalidator: None,
        trusted_proxy_identity: false,
    });
    let router = Router::new().nest_service("/mcp", mcp).merge(admin);
    Harness {
        _tmp: tmp,
        _store: store,
        server,
        router,
    }
}

fn post(body: &'static str, version: Option<&str>, session: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream");
    if let Some(version) = version {
        builder = builder.header("mcp-protocol-version", version);
    }
    if let Some(session) = session {
        builder = builder.header("mcp-session-id", session);
    }
    if version == Some("2026-07-28") {
        builder = builder
            .header("mcp-method", "tools/call")
            .header("mcp-name", "memory_status");
    }
    builder.body(Body::from(body)).unwrap()
}

/// Send one request and return its JSON-RPC message plus any session id,
/// whether the reply is plain JSON (stateless) or one SSE event (stateful).
async fn call(router: &Router, request: Request<Body>) -> (Option<String>, Value) {
    let resp = router.clone().oneshot(request).await.unwrap();
    let status = resp.status();
    let session = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(resp.into_body(), 2_000_000)
        .await
        .unwrap();
    let body = String::from_utf8_lossy(&bytes).into_owned();
    assert!(status.is_success(), "{status}: {body}");
    if body.trim().is_empty() {
        return (session, Value::Null);
    }
    let payload = body
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .find(|data| !data.trim().is_empty())
        .unwrap_or(&body);
    let json: Value =
        serde_json::from_str(payload.trim()).unwrap_or_else(|_| panic!("not JSON-RPC: {body}"));
    (session, json)
}

async fn tool_call(router: &Router, request: Request<Body>) {
    let (_, json) = call(router, request).await;
    assert!(json.get("error").is_none(), "{json}");
    assert!(json["result"]["content"].is_array(), "{json}");
}

async fn by_client(h: &Harness) -> Value {
    h.server.flush_client_activity_now().await;
    let resp = h
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin/activity/by-client")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 2_000_000)
        .await
        .unwrap();
    serde_json::from_slice::<Value>(&bytes).unwrap()["by_client"].clone()
}

/// A stateless legacy client sends `initialize` and `tools/call` as separate
/// requests; the call itself carries no client identity, so it is booked to
/// `unknown`, never to the SDK's stand-in name.
#[tokio::test]
async fn stateless_legacy_call_falls_back_to_unknown() {
    let h = harness(false).await;
    call(&h.router, post(LEGACY_INITIALIZE, None, None)).await;
    tool_call(&h.router, post(LEGACY_STATUS, Some(LEGACY_VERSION), None)).await;
    assert_eq!(
        by_client(&h).await,
        json!([{ "client": "unknown", "reads": 1, "writes": 0 }])
    );
}

/// The documented middle rung: a stateless legacy call behind an
/// authenticated proxy is booked to the proxy's actor-agent label.
#[tokio::test]
async fn stateless_legacy_call_uses_the_proxy_agent_label() {
    let h = harness(false).await;
    let mut request = post(LEGACY_STATUS, Some(LEGACY_VERSION), None);
    request.extensions_mut().insert(ActorContext {
        agent: Some("proxied-agent".into()),
        ..Default::default()
    });
    tool_call(&h.router, request).await;
    assert_eq!(
        by_client(&h).await,
        json!([{ "client": "proxied-agent", "reads": 1, "writes": 0 }])
    );
}

/// A 2026-07-28 call names its client in `_meta` on every request; that name
/// wins in either server mode (the revision is always served statelessly).
/// Without the optional key the call falls back like a legacy one.
#[tokio::test]
async fn modern_call_is_labelled_by_its_request_client_info() {
    for stateful in [false, true] {
        let h = harness(stateful).await;
        tool_call(&h.router, post(MODERN_STATUS, Some("2026-07-28"), None)).await;
        tool_call(
            &h.router,
            post(MODERN_STATUS_ANONYMOUS, Some("2026-07-28"), None),
        )
        .await;
        assert_eq!(
            by_client(&h).await,
            json!([
                { "client": "modern-client", "reads": 1, "writes": 0 },
                { "client": "unknown", "reads": 1, "writes": 0 },
            ]),
            "stateful={stateful}"
        );
    }
}

/// Control: a stateful legacy session keeps the handshake's client name.
#[tokio::test]
async fn stateful_legacy_session_keeps_the_handshake_client_name() {
    let h = harness(true).await;
    let (session, init) = call(&h.router, post(LEGACY_INITIALIZE, None, None)).await;
    assert_eq!(init["result"]["protocolVersion"], LEGACY_VERSION, "{init}");
    let session = session.expect("stateful initialize issues a session id");
    call(
        &h.router,
        post(INITIALIZED, Some(LEGACY_VERSION), Some(&session)),
    )
    .await;
    tool_call(
        &h.router,
        post(LEGACY_STATUS, Some(LEGACY_VERSION), Some(&session)),
    )
    .await;
    assert_eq!(
        by_client(&h).await,
        json!([{ "client": "example-client", "reads": 1, "writes": 0 }])
    );
}
