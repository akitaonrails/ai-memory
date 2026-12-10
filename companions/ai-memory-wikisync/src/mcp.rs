//! The only write seam: the public `memory_write_page` and
//! `memory_delete_page` MCP tools.
//!
//! Imports and deletes never touch the wiki directory or SQLite. They call
//! the same tools an agent calls, so sanitization, admission, attribution and
//! scope resolution all apply. The request carries `workspace` and `project`
//! explicitly on every call; this companion has no session to route by.
//!
//! Every write and delete is conditional (`expected_page_id` or
//! `create_only`), so a page that changed after the sync classified it is
//! refused by the server instead of overwritten.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use reqwest::header::HeaderValue;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use url::Url;

use crate::page_file::PageMeta;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Bound on a tool error echoed to the terminal.
const ERROR_PREVIEW: usize = 300;
/// Bound on an MCP response body buffered from the server (4 MiB).
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// JSON-RPC `invalid_request`, the code a failed precondition carries.
const INVALID_REQUEST: i64 = -32600;
/// The server release that added conditional writes and deletes.
const MIN_SERVER: &str = "3.0";
const MCP_SESSION_ID: &str = "mcp-session-id";
const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

/// What a conditional write requires of the server's current page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Precondition<'a> {
    /// The page's latest version must still be this id.
    Latest(&'a str),
    /// No page may exist at the path.
    Absent,
}

/// The server refused a conditional write or delete because the page is no
/// longer the version the sync classified; nothing was changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreconditionFailed {
    pub path: String,
    pub expected_page_id: Option<String>,
    pub current_page_id: Option<String>,
}

impl fmt::Display for PreconditionFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} changed on the server during this run (expected version {}, now {})",
            preview(&self.path),
            self.expected_page_id
                .as_deref()
                .map_or("none".into(), preview),
            self.current_page_id
                .as_deref()
                .map_or("none".into(), preview),
        )
    }
}

impl std::error::Error for PreconditionFailed {}

/// The typed precondition failure in a JSON-RPC error, if that is what it is.
fn precondition_failure(error: &Value) -> Option<PreconditionFailed> {
    let data = error.get("data")?;
    if error.get("code").and_then(Value::as_i64) != Some(INVALID_REQUEST)
        || data.get("reason").and_then(Value::as_str) != Some("precondition_failed")
    {
        return None;
    }
    let text = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(PreconditionFailed {
        path: text("path").unwrap_or_default(),
        expected_page_id: text("expected_page_id"),
        current_page_id: text("current_page_id"),
    })
}

pub struct McpClient {
    http: reqwest::Client,
    url: Url,
    token: Option<String>,
    session_id: OnceCell<Option<HeaderValue>>,
    next_request_id: AtomicU64,
}

impl McpClient {
    /// `server` is the origin `ApiClient::new` already validated.
    pub fn new(server: &str, token: Option<String>) -> Result<Self> {
        let mut url =
            Url::parse(server).map_err(|e| anyhow!("invalid --server {server:?}: {e}"))?;
        url.set_path("/mcp");
        let token = token.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        // Never follow a redirect: a 307/308 would replay the bearer POST,
        // page body included, to the `Location` origin (#1932).
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| anyhow!("cannot build HTTP client: {e}"))?;
        Ok(Self {
            http,
            url,
            token,
            session_id: OnceCell::new(),
            next_request_id: AtomicU64::new(2),
        })
    }

    /// Check the tools and precondition arguments needed by the sync plan
    /// before sending any mutations.
    pub async fn ensure_conditional_tools(&self, required: &[(&str, &str)]) -> Result<()> {
        let result = self.request("tools/list", json!({})).await?;
        let tools = result
            .get("tools")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("MCP tools/list response is missing the tool list"))?;
        for &(name, argument) in required {
            let Some(tool) = tools
                .iter()
                .find(|tool| tool.get("name").and_then(Value::as_str) == Some(name))
            else {
                bail!("{name} is unavailable on this server; check the MCP tool profile");
            };
            if tool
                .pointer("/inputSchema/properties")
                .and_then(|properties| properties.get(argument))
                .is_none()
            {
                bail!("{}; {name} does not advertise {argument}", server_too_old());
            }
        }
        Ok(())
    }

    /// Replace (or create) one page with exactly `meta` and `body`, only if
    /// `precondition` still holds. The tool clears whatever the call omits,
    /// which is why every field the file carries is sent, defaults included.
    /// Returns the new version id.
    pub async fn write_page(
        &self,
        scope: &Scope<'_>,
        path: &str,
        meta: &PageMeta,
        body: &str,
        precondition: Precondition<'_>,
    ) -> Result<Option<String>> {
        let mut arguments = json!({
            "workspace": scope.workspace,
            "project": scope.project,
            "path": path,
            "body": body,
            "tags": meta.tags,
            "pinned": meta.pinned,
        });
        if let Some(title) = &meta.title {
            arguments["title"] = json!(title);
        }
        if let Some(tier) = &meta.tier {
            arguments["tier"] = json!(tier);
        }
        match precondition {
            Precondition::Latest(id) => arguments["expected_page_id"] = json!(id),
            Precondition::Absent => arguments["create_only"] = json!(true),
        }
        let result = self.call_tool("memory_write_page", arguments).await?;
        Ok(tool_json(&result)
            .and_then(|written| written.get("page_id")?.as_str().map(str::to_owned)))
    }

    /// Delete one page, only if its latest version is still `expected_page_id`.
    pub async fn delete_page(
        &self,
        scope: &Scope<'_>,
        path: &str,
        expected_page_id: &str,
    ) -> Result<()> {
        let arguments = json!({
            "workspace": scope.workspace,
            "project": scope.project,
            "path": path,
            "expected_page_id": expected_page_id,
        });
        self.call_tool("memory_delete_page", arguments).await?;
        Ok(())
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value> {
        let result = self
            .request("tools/call", json!({"name": name, "arguments": arguments}))
            .await
            .map_err(|error| match error.downcast::<PreconditionFailed>() {
                Ok(failed) => anyhow::Error::new(failed),
                Err(error) => error.context(format!("MCP {name} failed")),
            })?;
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            let detail = result
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or("no detail");
            bail!("MCP {name} refused the call: {}", preview(detail));
        }
        Ok(result)
    }

    /// One JSON-RPC request; its `result`, or the error it answered with.
    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let session_id = self
            .session_id
            .get_or_try_init(|| self.initialize())
            .await?;
        let response = self
            .post(
                method,
                json!({
                    "jsonrpc": "2.0",
                    "id": self.next_request_id.fetch_add(1, Ordering::Relaxed),
                    "method": method,
                    "params": params,
                }),
                session_id.as_ref(),
            )
            .await?;
        rpc_result(method, response).await
    }

    async fn initialize(&self) -> Result<Option<HeaderValue>> {
        let response = self.post("initialize", json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "ai-memory-wikisync", "version": env!("CARGO_PKG_VERSION")}
            }
        }), None).await?;
        let session_id = response.headers().get(MCP_SESSION_ID).cloned();
        let result = rpc_result("initialize", response).await?;
        if result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .is_none()
        {
            bail!("MCP initialize answered without a protocol version");
        }
        if let Some(session_id) = &session_id {
            let bytes = session_id.as_bytes();
            if bytes.is_empty() || !bytes.iter().all(|b| (0x21..=0x7e).contains(b)) {
                bail!("MCP initialize returned an invalid session id");
            }
            self.post(
                "notifications/initialized",
                json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/initialized"
                }),
                Some(session_id),
            )
            .await?;
        }
        Ok(session_id)
    }

    async fn post(
        &self,
        method: &str,
        request: Value,
        session_id: Option<&HeaderValue>,
    ) -> Result<reqwest::Response> {
        let mut builder = self
            .http
            .post(self.url.clone())
            // The streamable HTTP transport refuses a request that does not
            // accept both; it answers plain JSON in its default stateless
            // mode and SSE frames in stateful mode.
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .json(&request);
        if let Some(token) = &self.token {
            builder = builder.bearer_auth(token);
        }
        if let Some(session_id) = session_id {
            builder = builder.header(MCP_SESSION_ID, session_id);
        }
        let response = builder
            .send()
            .await
            .map_err(|e| anyhow!("MCP {method} request to {} failed: {e}", self.url))?;
        let status = response.status();
        if status.is_redirection() {
            bail!(
                "MCP {method} returned HTTP {status}, a redirect wikisync does not follow; \
                 point --server at the ai-memory server itself, not a proxy or login portal"
            );
        }
        if !status.is_success() {
            let text = read_capped_body(response, method).await?;
            bail!("MCP {method} returned HTTP {status}: {}", preview(&text));
        }
        Ok(response)
    }
}

async fn read_capped_body(mut response: reqwest::Response, method: &str) -> Result<String> {
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        bail!("MCP {method} response exceeds {MAX_RESPONSE_BYTES} bytes");
    }
    let mut body: Vec<u8> = Vec::new();
    loop {
        let chunk = response
            .chunk()
            .await
            .map_err(|e| anyhow!("reading the MCP {method} response failed: {e}"))?;
        let Some(chunk) = chunk else { break };
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            bail!("MCP {method} response exceeds {MAX_RESPONSE_BYTES} bytes");
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|e| anyhow!("MCP {method} response was not UTF-8: {e}"))
}

async fn rpc_result(method: &str, response: reqwest::Response) -> Result<Value> {
    let text = read_capped_body(response, method).await?;
    let mut message = json_rpc_message(&text)
        .ok_or_else(|| anyhow!("MCP {method} answered with no JSON-RPC message"))?;
    if let Some(error) = message.get("error") {
        if let Some(failed) = precondition_failure(error) {
            return Err(anyhow::Error::new(failed));
        }
        bail!("MCP {method} failed: {}", preview(&error.to_string()));
    }
    message
        .get_mut("result")
        .map(Value::take)
        .ok_or_else(|| anyhow!("MCP {method} answered with no result"))
}

/// The explicit scope every call carries.
#[derive(Debug, Clone, Copy)]
pub struct Scope<'a> {
    pub workspace: &'a str,
    pub project: &'a str,
}

/// The refusal for a server without conditional writes.
pub fn server_too_old() -> String {
    format!(
        "server too old for sync --apply; needs ai-memory >= {MIN_SERVER} (conditional \
         page writes)"
    )
}

/// The JSON a tool returned as its first text content, if any.
fn tool_json(result: &Value) -> Option<Value> {
    let text = result.pointer("/content/0/text")?.as_str()?;
    serde_json::from_str(text).ok()
}

/// The JSON-RPC message in a response body: the body itself, or the last
/// `data:` frame of an SSE stream.
fn json_rpc_message(text: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return Some(value);
    }
    text.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .next_back()
}

/// Server text is untrusted: bound it and neutralise control characters so
/// it cannot drive the terminal.
fn preview(text: &str) -> String {
    text.chars()
        .take(ERROR_PREVIEW)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_plain_json_and_sse_frames() {
        let plain = r#"{"jsonrpc":"2.0","id":1,"result":{"isError":false}}"#;
        assert_eq!(json_rpc_message(plain).unwrap()["id"], 1);
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n";
        assert!(json_rpc_message(sse).unwrap().get("result").is_some());
        assert!(json_rpc_message("event: ping\n\n").is_none());
    }

    #[test]
    fn precondition_errors_are_typed() {
        let error = json!({
            "code": -32600,
            "message": "precondition failed",
            "data": {
                "reason": "precondition_failed",
                "path": "notes/a.md",
                "expected_page_id": "v1",
                "current_page_id": null,
            },
        });
        assert_eq!(
            precondition_failure(&error),
            Some(PreconditionFailed {
                path: "notes/a.md".into(),
                expected_page_id: Some("v1".into()),
                current_page_id: None,
            })
        );
        let other_reason = json!({"code": -32600, "data": {"reason": "nope"}});
        assert_eq!(precondition_failure(&other_reason), None);
        let other_code = json!({"code": -32602, "data": {"reason": "precondition_failed"}});
        assert_eq!(precondition_failure(&other_code), None);
        assert_eq!(precondition_failure(&json!({"code": -32600})), None);
    }

    #[test]
    fn previews_are_bounded_and_inert() {
        let hostile = format!("\u{1b}[31m{}", "x".repeat(1_000));
        let shown = preview(&hostile);
        assert!(!shown.contains('\u{1b}'));
        assert_eq!(shown.chars().count(), ERROR_PREVIEW);
    }

    #[test]
    fn empty_or_whitespace_token_is_dropped_and_non_empty_token_is_trimmed() {
        for blank in [None, Some(String::new()), Some("  \t\n ".into())] {
            let client = McpClient::new("http://127.0.0.1:49374", blank).unwrap();
            assert!(client.token.is_none());
        }
        let client = McpClient::new("http://127.0.0.1:49374", Some("  tok  ".into())).unwrap();
        assert_eq!(client.token.as_deref(), Some("tok"));
    }

    #[tokio::test]
    async fn mcp_client_refuses_oversized_response_bodies() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::TcpListener;

        const HUGE: usize = 5 * 1024 * 1024;
        let init_ok = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "serverInfo": {"name": "mock", "version": "3.7.4"}
            }
        })
        .to_string();

        // (1) Content-Length over cap on initialize.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut scratch = [0_u8; 4096];
            let _ = stream.read(&mut scratch).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {HUGE}\r\nconnection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.shutdown().await;
        });
        let client = McpClient::new(&format!("http://{addr}"), None).unwrap();
        let err = client.ensure_conditional_tools(&[]).await.unwrap_err();
        assert!(
            err.to_string().contains("MCP initialize response exceeds"),
            "{err}"
        );
        server.await.unwrap();

        // (2) Post-initialize chunked stream over cap on tools/list.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let init_body = init_ok.clone();
        let server = tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut scratch = [0_u8; 4096];
            let _ = s1.read(&mut scratch).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{init_body}",
                init_body.len()
            );
            let _ = s1.write_all(resp.as_bytes()).await;
            let _ = s1.shutdown().await;

            let (mut s2, _) = listener.accept().await.unwrap();
            let _ = s2.read(&mut scratch).await;
            if s2
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
                )
                .await
                .is_ok()
            {
                let chunk = [b'x'; 64 * 1024];
                let prefix = format!("{:x}\r\n", chunk.len());
                let mut sent = 0;
                while sent < HUGE {
                    if s2.write_all(prefix.as_bytes()).await.is_err()
                        || s2.write_all(&chunk).await.is_err()
                        || s2.write_all(b"\r\n").await.is_err()
                    {
                        break;
                    }
                    sent += chunk.len();
                }
            }
            let _ = s2.shutdown().await;
        });
        let client = McpClient::new(&format!("http://{addr}"), None).unwrap();
        let err = client.ensure_conditional_tools(&[]).await.unwrap_err();
        assert!(
            err.to_string().contains("MCP tools/list response exceeds"),
            "{err}"
        );
        server.await.unwrap();

        // (3) Control: under-cap tools/list succeeds.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut scratch = [0_u8; 4096];
            let _ = s1.read(&mut scratch).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{init_ok}",
                init_ok.len()
            );
            let _ = s1.write_all(resp.as_bytes()).await;
            let _ = s1.shutdown().await;

            let (mut s2, _) = listener.accept().await.unwrap();
            let _ = s2.read(&mut scratch).await;
            let tools = json!({
                "jsonrpc": "2.0",
                "id": 2,
                "result": {"tools": []}
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{tools}",
                tools.len()
            );
            let _ = s2.write_all(resp.as_bytes()).await;
            let _ = s2.shutdown().await;
        });
        let client = McpClient::new(&format!("http://{addr}"), None).unwrap();
        client.ensure_conditional_tools(&[]).await.unwrap();
        server.await.unwrap();
    }
}
