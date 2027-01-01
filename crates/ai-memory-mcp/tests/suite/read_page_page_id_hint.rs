//! A query hit carries the page `id` next to its `path`. Agents read
//! `sessions/<that id>.md`, which never exists; the error names the real path.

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
    v
}

#[tokio::test]
async fn reading_a_session_path_built_from_a_page_id_names_the_real_path() {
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
    let router = mount(
        AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, proj).with_wiki(wiki),
    );

    let path = "sessions/01890000-0000-7000-8000-000000000001.md";
    let mut ids = Vec::new();
    for body in ["first version", "second version"] {
        let written = call(
            &router,
            "memory_write_page",
            json!({ "workspace": "default", "project": "scratch", "path": path, "body": body }),
        )
        .await;
        let text = written["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("page not written: {written}"));
        let page: Value = serde_json::from_str(text).expect("tool text");
        ids.push(page["page_id"].as_str().expect("page_id").to_string());
    }

    // The id of the current version and of a superseded one both lead back.
    for id in &ids {
        let read = call(
            &router,
            "memory_read_page",
            json!({ "workspace": "default", "project": "scratch", "path": format!("sessions/{id}.md") }),
        )
        .await;
        let message = read["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(&format!("read path {path}")), "{read}");
    }

    let unknown = call(
        &router,
        "memory_read_page",
        json!({ "workspace": "default", "project": "scratch",
                "path": "sessions/01890000-0000-7000-8000-00000000ffff.md" }),
    )
    .await;
    let message = unknown["error"]["message"].as_str().unwrap_or_default();
    assert!(!message.contains("page id"), "{unknown}");
}

/// The hint resolves a page id only inside the project being read: a page id
/// from a sibling project or another workspace must not reveal that page's path.
#[tokio::test]
async fn a_page_id_from_another_scope_gets_no_path_hint() {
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
    let router = mount(
        AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, proj).with_wiki(wiki),
    );

    let foreign_path = "sessions/01890000-0000-7000-8000-0000000000aa.md";
    let mut foreign_ids = Vec::new();
    for (workspace, project) in [("default", "sibling"), ("other", "scratch")] {
        let written = call(
            &router,
            "memory_write_page",
            json!({ "workspace": workspace, "project": project,
                    "path": foreign_path, "body": "foreign session" }),
        )
        .await;
        let text = written["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("page not written: {written}"));
        let page: Value = serde_json::from_str(text).expect("tool text");
        foreign_ids.push(page["page_id"].as_str().expect("page_id").to_string());
    }

    for id in &foreign_ids {
        let read = call(
            &router,
            "memory_read_page",
            json!({ "workspace": "default", "project": "scratch",
                    "path": format!("sessions/{id}.md") }),
        )
        .await;
        let message = read["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("not found in resolved scope"), "{read}");
        assert!(
            !message.contains("page id") && !message.contains(foreign_path),
            "a foreign page id must not reveal its path: {read}"
        );
    }

    // Control: the foreign scopes can read their own page at its real path.
    let own = call(
        &router,
        "memory_read_page",
        json!({ "workspace": "default", "project": "sibling", "path": foreign_path }),
    )
    .await;
    assert!(own["result"].is_object(), "{own}");
}
