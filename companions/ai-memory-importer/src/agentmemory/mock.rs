//! A stateful stand-in for the ai-memory MCP and hook endpoints the
//! agentmemory routes call. It enforces the server's conditional-write
//! semantics (`create_only`, `expected_page_id`), keeps each path's version
//! chain, and can fail a chosen write before or after applying it.

use std::collections::{BTreeMap, BTreeSet};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};

use crate::test_http::{read_http_request, respond_json};

/// One stored version of a page.
#[derive(Debug, Clone)]
pub(crate) struct StoredVersion {
    pub(crate) page_id: String,
    pub(crate) body: String,
    pub(crate) arguments: Value,
}

/// Where and when the mock fails a `memory_write_page` call (1-based count of
/// write calls).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Failure {
    /// Answer HTTP 500 without storing anything.
    Before(usize),
    /// Store the write, then answer HTTP 500, as a crash after the server
    /// committed but before the client recorded it would look.
    After(usize),
}

#[derive(Debug, Default)]
pub(crate) struct MockState {
    /// `(workspace, project, path)` → versions, oldest first.
    pub(crate) pages: BTreeMap<(String, String, String), Vec<StoredVersion>>,
    pub(crate) scopes: BTreeSet<(String, String)>,
    /// Every request path the mock saw, in order.
    pub(crate) requests: Vec<String>,
    pub(crate) write_calls: usize,
    pub(crate) next_hook_ack: Option<Value>,
    pub(crate) failure: Option<Failure>,
    pub(crate) fail_read_page: bool,
    /// Advertise `create_only` in `tools/list` (a 3.0+ server).
    pub(crate) conditional: bool,
    pub(crate) batch: bool,
    pub(crate) batch_calls: usize,
    pub(crate) hook_batches: Vec<Value>,
    /// Answer HTTP 500 to the next `/hook/batch` request without recording it.
    pub(crate) fail_hook_batch: bool,
    next_id: usize,
}

impl MockState {
    pub(crate) fn chain(&self, workspace: &str, project: &str, path: &str) -> Vec<StoredVersion> {
        self.pages
            .get(&(workspace.into(), project.into(), path.into()))
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn stored_versions(&self) -> usize {
        self.pages.values().map(Vec::len).sum()
    }
}

pub(crate) struct MockServer {
    pub(crate) url: String,
    pub(crate) state: Arc<Mutex<MockState>>,
}

impl MockServer {
    /// Start a mock that knows `scopes` and advertises conditional writes.
    pub(crate) fn start(scopes: &[(&str, &str)]) -> Self {
        let state = Arc::new(Mutex::new(MockState {
            conditional: true,
            batch: true,
            scopes: scopes
                .iter()
                .map(|(w, p)| ((*w).to_owned(), (*p).to_owned()))
                .collect(),
            ..MockState::default()
        }));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let shared = Arc::clone(&state);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let (headers, body) = read_http_request(&mut stream);
                let path = headers
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let (status, reply) = handle(&shared, &path, &body);
                respond_json(&mut stream, status, &reply.to_string());
            }
        });
        Self { url, state }
    }

    pub(crate) fn state(&self) -> std::sync::MutexGuard<'_, MockState> {
        self.state.lock().unwrap()
    }
}

fn handle(state: &Mutex<MockState>, path: &str, body: &[u8]) -> (&'static str, Value) {
    let mut state = state.lock().unwrap();
    state.requests.push(path.to_owned());
    let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    if path.starts_with("/hook/batch") {
        if state.fail_hook_batch {
            state.fail_hook_batch = false;
            return ("500 Internal Server Error", json!({"accepted": 0}));
        }
        let accepted = request.as_array().map_or(0, Vec::len);
        state.hook_batches.push(request);
        let ack = state
            .next_hook_ack
            .take()
            .unwrap_or_else(|| json!({"accepted": accepted}));
        return ("200 OK", ack);
    }
    match request["method"].as_str() {
        Some("initialize") => (
            "200 OK",
            rpc(json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "serverInfo": {"name": "mock", "version": "3.2.10"}
            })),
        ),
        Some("tools/list") => {
            let mut properties = json!({"path": {}, "body": {}});
            if state.conditional {
                properties["create_only"] = json!({"type": "boolean"});
                properties["expected_page_id"] = json!({"type": "string"});
            }
            let mut tools = vec![json!({
                "name": "memory_write_page", "inputSchema": {"properties": properties}
            })];
            if state.batch {
                tools.push(json!({
                    "name": "memory_write_pages_batch", "inputSchema": {"properties": {"pages": {}}}
                }));
            }
            ("200 OK", rpc(json!({"tools": tools})))
        }
        Some("tools/call") => {
            let name = request["params"]["name"].as_str().unwrap_or_default();
            let arguments = request["params"]["arguments"].clone();
            let scope = (
                arguments["workspace"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                arguments["project"]
                    .as_str()
                    .or_else(|| arguments["project_id"].as_str())
                    .unwrap_or_default()
                    .to_owned(),
            );
            match name {
                "memory_recent" => {
                    if state.scopes.contains(&scope) {
                        ("200 OK", tool_text(&json!([])))
                    } else {
                        (
                            "200 OK",
                            rpc(
                                json!({"isError": true, "content": [{"type": "text", "text": "scope not found"}]}),
                            ),
                        )
                    }
                }
                "memory_resolve_write_target" => {
                    if state.scopes.contains(&scope) {
                        (
                            "200 OK",
                            tool_text(&json!({
                                "workspace": scope.0,
                                "project": scope.1,
                                "project_id": arguments["project_id"].as_str().unwrap_or("019a0000-0000-7000-8000-000000000000")
                            })),
                        )
                    } else {
                        (
                            "200 OK",
                            rpc(
                                json!({"isError": true, "content": [{"type": "text", "text": "scope not found"}]}),
                            ),
                        )
                    }
                }
                "memory_read_page" if state.fail_read_page => (
                    "503 Service Unavailable",
                    json!({"error": "temporarily unavailable"}),
                ),
                "memory_read_page" => {
                    let key = (
                        scope.0,
                        scope.1,
                        arguments["path"].as_str().unwrap_or_default().to_owned(),
                    );
                    match state.pages.get(&key).and_then(|chain| chain.last()) {
                        Some(latest) => {
                            let (body, truncated, total_chars) =
                                read_page_body(&latest.body, &arguments);
                            (
                                "200 OK",
                                tool_text(&json!({
                                    "path": key.2,
                                    "page_id": latest.page_id,
                                    "frontmatter": {
                                        "title": latest.arguments["title"],
                                        "tags": latest.arguments["tags"],
                                        "kind": latest.arguments["kind"],
                                        "tier": latest.arguments["tier"],
                                    },
                                    "body": body,
                                    "truncated": truncated,
                                    "total_chars": total_chars,
                                })),
                            )
                        }
                        None => (
                            "200 OK",
                            rpc(
                                json!({"isError": true, "content": [{"type": "text", "text": "page not found"}]}),
                            ),
                        ),
                    }
                }
                "memory_write_page" => write(&mut state, scope, arguments),
                "memory_write_pages_batch" => batch_write(&mut state, scope, arguments),
                other => (
                    "200 OK",
                    rpc(
                        json!({"isError": true, "content": [{"type": "text", "text": format!("unknown tool {other}")}]}),
                    ),
                ),
            }
        }
        _ => ("400 Bad Request", json!({"error": "bad request"})),
    }
}

fn batch_write(
    state: &mut MockState,
    scope: (String, String),
    arguments: Value,
) -> (&'static str, Value) {
    state.batch_calls += 1;
    let Some(items) = arguments["pages"].as_array() else {
        return ("400 Bad Request", json!({"error": "pages missing"}));
    };
    let first_call = state.write_calls + 1;
    let last_call = state.write_calls + items.len();
    if matches!(state.failure, Some(Failure::Before(n)) if (first_call..=last_call).contains(&n)) {
        state.write_calls = last_call;
        return ("500 Internal Server Error", json!({"error": "injected"}));
    }
    for (index, item) in items.iter().enumerate() {
        let key = (
            scope.0.clone(),
            scope.1.clone(),
            item["path"].as_str().unwrap_or_default().to_owned(),
        );
        let current = state
            .pages
            .get(&key)
            .and_then(|chain| chain.last())
            .map(|version| version.page_id.clone());
        let holds = if item["create_only"].as_bool() == Some(true) {
            current.is_none()
        } else {
            item["expected_page_id"]
                .as_str()
                .is_some_and(|expected| current.as_deref() == Some(expected))
        };
        if !holds {
            return (
                "200 OK",
                json!({"jsonrpc":"2.0","id":1,"error":{
                    "code":-32600,"message":"precondition failed",
                    "data":{"reason":"precondition_failed","index":index,"path":key.2,"current_page_id":current}
                }}),
            );
        }
    }
    state.write_calls = last_call;
    let mut response = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        state.next_id += 1;
        let page_id = format!("page-{}", state.next_id);
        let key = (
            scope.0.clone(),
            scope.1.clone(),
            item["path"].as_str().unwrap_or_default().to_owned(),
        );
        state
            .pages
            .entry(key.clone())
            .or_default()
            .push(StoredVersion {
                page_id: page_id.clone(),
                body: item["body"].as_str().unwrap_or_default().to_owned(),
                arguments: item.clone(),
            });
        response.push(json!({"index":index,"path":key.2,"page_id":page_id}));
    }
    state.scopes.insert(scope);
    if matches!(state.failure, Some(Failure::After(n)) if (first_call..=last_call).contains(&n)) {
        return (
            "500 Internal Server Error",
            json!({"error": "injected after commit"}),
        );
    }
    (
        "200 OK",
        tool_text(&json!({"pages":response,"checkpoint":"mock"})),
    )
}

fn write(
    state: &mut MockState,
    scope: (String, String),
    arguments: Value,
) -> (&'static str, Value) {
    state.write_calls += 1;
    let call = state.write_calls;
    if matches!(state.failure, Some(Failure::Before(n)) if n == call) {
        return ("500 Internal Server Error", json!({"error": "injected"}));
    }
    let key = (
        scope.0.clone(),
        scope.1.clone(),
        arguments["path"].as_str().unwrap_or_default().to_owned(),
    );
    let current = state
        .pages
        .get(&key)
        .and_then(|chain| chain.last())
        .map(|v| v.page_id.clone());
    let create_only = arguments["create_only"].as_bool() == Some(true);
    let expected = arguments["expected_page_id"].as_str().map(str::to_owned);
    let holds = if create_only {
        current.is_none()
    } else if let Some(expected) = &expected {
        current.as_deref() == Some(expected.as_str())
    } else {
        true
    };
    if !holds {
        return (
            "200 OK",
            json!({"jsonrpc": "2.0", "id": 1, "error": {
                "code": -32600,
                "message": "precondition failed",
                "data": {"reason": "precondition_failed", "path": key.2, "current_page_id": current},
            }}),
        );
    }
    state.next_id += 1;
    let page_id = format!("page-{}", state.next_id);
    state.scopes.insert(scope);
    state
        .pages
        .entry(key.clone())
        .or_default()
        .push(StoredVersion {
            page_id: page_id.clone(),
            body: arguments["body"].as_str().unwrap_or_default().to_owned(),
            arguments,
        });
    if matches!(state.failure, Some(Failure::After(n)) if n == call) {
        return (
            "500 Internal Server Error",
            json!({"error": "injected after commit"}),
        );
    }
    (
        "200 OK",
        tool_text(&json!({"page_id": page_id, "path": key.2})),
    )
}

fn rpc(result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "result": result})
}

fn tool_text(value: &Value) -> Value {
    rpc(json!({"content": [{"type": "text", "text": value.to_string()}]}))
}

/// The body `memory_read_page` returns, as the server cuts it since 3.3.0
/// (#1827): at `max_chars` characters (12,000 when the caller sends none,
/// clamped to 500..=64,000) with a visible marker, plus `truncated` and
/// `total_chars` (`READ_PAGE_*` in ai-memory-mcp `server.rs`).
fn read_page_body(body: &str, arguments: &Value) -> (String, bool, usize) {
    let max_chars = arguments["max_chars"]
        .as_u64()
        .map_or(12_000, |requested| requested.clamp(500, 64_000)) as usize;
    let total_chars = body.chars().count();
    if total_chars <= max_chars {
        return (body.to_owned(), false, total_chars);
    }
    let mut cut: String = body.chars().take(max_chars).collect();
    cut.push_str(&format!(
        "\n[body truncated; {} chars omitted]",
        total_chars - max_chars
    ));
    (cut, true, total_chars)
}
