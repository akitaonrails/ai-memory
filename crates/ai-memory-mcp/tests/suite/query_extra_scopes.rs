//! `[recall] extra_scopes` (#2696) through the real `memory_query` tool and the
//! production auth stack (`require_bearer`, `aim_` DB-user tokens, a root
//! bearer). A project's stored extra scopes widen a single-project query, but
//! only into projects the caller may read: a refused extra scope must look
//! exactly like one that does not exist, explicit `scopes` / `global` / `as_of`
//! must ignore the list, and a grant in one workspace must not open a
//! same-named project in another. Every refusal sits beside a control that
//! shows the authorized hit does appear (security-boundaries row 1b2).

use ai_memory_core::{
    ActorContext, ApiCredentialId, NewPage, NewUser, PagePath, ProjectId, Tier, UserRole,
    WorkspaceId,
};
use ai_memory_mcp::AiMemoryServer;
use ai_memory_mcp::auth::{AuthState, require_bearer};
use ai_memory_store::{
    AccessMode, GrantLevel, ScopeName, Store, TokenPepper, generate_api_key, hash_token,
};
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
const PEPPER: &str = "test-pepper-query-extra-scopes-1234567890";

struct Harness {
    http: Router,
    store: Store,
    repo: ProjectId,
    shared: ProjectId,
    _tmp: TempDir,
}

fn page(ws: WorkspaceId, proj: ProjectId, path: &str, body: &str) -> NewPage {
    NewPage {
        workspace_id: ws,
        project_id: proj,
        path: PagePath::new(path).unwrap(),
        title: path.to_string(),
        body: body.into(),
        tier: Tier::Semantic,
        frontmatter_json: json!({}),
        pinned: false,
        links: Vec::new(),
        author_id: None,
        expires_at: None,
        entities: Vec::new(),
        evidence: Vec::new(),
        trust_class: None,
    }
}

/// `default/repo` (open, the baked current project) is the repository;
/// `default/shared` and `other/shared` are restricted shared projects. Every
/// project holds one page matching `zebra`.
async fn harness() -> Harness {
    let tmp = TempDir::new().expect("tempdir");
    let store = Store::open(tmp.path()).expect("store");
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let other_ws = store.writer.get_or_create_workspace("other").await.unwrap();
    let repo = store
        .writer
        .get_or_create_project(ws, "repo", None)
        .await
        .unwrap();
    let shared = store
        .writer
        .get_or_create_project(ws, "shared", None)
        .await
        .unwrap();
    let other_shared = store
        .writer
        .get_or_create_project(other_ws, "shared", None)
        .await
        .unwrap();
    for project in [shared, other_shared] {
        store
            .writer
            .set_access_mode(project, AccessMode::Restricted)
            .await
            .unwrap();
    }
    for (w, p, path, body) in [
        (
            ws,
            repo,
            "notes/repo.md",
            "zebra fact owned by the repository",
        ),
        (
            ws,
            shared,
            "notes/shared.md",
            "zebra fact from the shared context",
        ),
        (
            other_ws,
            other_shared,
            "notes/foreign.md",
            "zebra fact from another workspace",
        ),
    ] {
        store
            .writer
            .upsert_page(page(w, p, path, body))
            .await
            .unwrap();
    }
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).expect("wiki");
    let server =
        AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, repo).with_wiki(wiki);
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    let auth = AuthState::new(Some(ROOT_TOKEN.to_string()))
        .with_root_actor(ActorContext {
            user: Some("root".to_string()),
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
        repo,
        shared,
        _tmp: tmp,
    }
}

/// Mint a DB user with an `aim_` token and optional Read grants.
async fn db_user(h: &Harness, username: &str, read_on: &[ProjectId]) -> String {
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
    for project in read_on {
        h.store
            .writer
            .grant_memory(id, *project, GrantLevel::Read, None)
            .await
            .expect("grant");
    }
    token
}

async fn set_extra(h: &Harness, list: &[(&str, &str)]) {
    h.store
        .writer
        .set_project_extra_scopes(
            h.repo,
            list.iter().map(|(w, p)| ScopeName::new(*w, *p)).collect(),
        )
        .await
        .unwrap();
}

async fn query(h: &Harness, bearer: &str, arguments: Value) -> Value {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "memory_query", "arguments": arguments },
    });
    let req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("authorization", format!("Bearer {bearer}"))
        .body(Body::from(body.to_string()))
        .expect("mcp req");
    let resp = h.http.clone().oneshot(req).await.expect("oneshot");
    assert!(resp.status().is_success(), "HTTP {}", resp.status());
    let bytes = axum::body::to_bytes(resp.into_body(), 4_000_000)
        .await
        .expect("body");
    let text = String::from_utf8(bytes.to_vec()).expect("utf8");
    let v: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("non-JSON: {text}: {e}"));
    assert!(v.get("error").is_none(), "JSON-RPC error: {text}");
    assert_ne!(
        v.pointer("/result/isError").and_then(Value::as_bool),
        Some(true),
        "a stale or forbidden extra scope must never fail the query: {text}"
    );
    let joined = v
        .pointer("/result/content")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("missing result.content: {text}"))
        .iter()
        .filter_map(|i| i.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_str(&joined).unwrap_or_else(|e| panic!("tool text not JSON: {joined}: {e}"))
}

/// `(path, workspace, project, scope)` of every `hits` entry, in order: the
/// part of a response that would differ if a refused scope leaked.
fn hit_view(resp: &Value) -> Vec<(String, Value, Value, Value)> {
    resp["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("no hits: {resp}"))
        .iter()
        .map(|hit| {
            (
                hit["path"].as_str().unwrap_or_default().to_owned(),
                hit["workspace"].clone(),
                hit["project"].clone(),
                hit["scope"].clone(),
            )
        })
        .collect()
}

fn paths(resp: &Value) -> Vec<String> {
    hit_view(resp).into_iter().map(|(path, ..)| path).collect()
}

fn single(project: &str) -> Value {
    json!({ "query": "zebra", "workspace": "default", "project": project })
}

/// Control: a reader granted the shared project gets its page merged into the
/// ranked hits, tagged with its scope, for a single-project query whether the
/// project is named explicitly or left implicit. The repository's own hit
/// stays untagged.
#[tokio::test]
async fn granted_reader_gets_ranked_extra_hits_tagged_with_their_scope() {
    let h = harness().await;
    set_extra(&h, &[("default", "shared")]).await;
    let reader = db_user(&h, "reader", &[h.shared]).await;

    for (who, bearer, args) in [
        ("reader explicit", reader.as_str(), single("repo")),
        ("root implicit", ROOT_TOKEN, json!({ "query": "zebra" })),
    ] {
        let view = hit_view(&query(&h, bearer, args).await);
        assert!(
            view.contains(&(
                "notes/shared.md".into(),
                json!("default"),
                json!("shared"),
                json!("extra"),
            )),
            "{who}: {view:?}"
        );
        assert!(
            view.contains(&(
                "notes/repo.md".into(),
                Value::Null,
                Value::Null,
                Value::Null
            )),
            "{who}: {view:?}"
        );
        assert!(
            !view.iter().any(|(path, ..)| path == "notes/foreign.md"),
            "{who}: an unlisted project leaked: {view:?}"
        );
    }
}

/// Adversarial: a DB user's repository names a restricted project they hold no
/// grant on. The query neither fails nor returns a hit from it, and its
/// response matches the one for a name that does not exist, so it is not an
/// existence oracle either.
#[tokio::test]
async fn forbidden_extra_scope_is_silent_and_indistinguishable_from_missing() {
    let h = harness().await;
    let outsider = db_user(&h, "outsider", &[]).await;

    set_extra(&h, &[("default", "shared")]).await;
    let forbidden = query(&h, &outsider, single("repo")).await;
    assert_eq!(paths(&forbidden), vec!["notes/repo.md".to_string()]);
    assert!(!forbidden.to_string().contains("shared"), "{forbidden}");

    set_extra(&h, &[("default", "does-not-exist")]).await;
    let missing = query(&h, &outsider, single("repo")).await;
    assert_eq!(hit_view(&forbidden), hit_view(&missing));
    for key in ["raw_hits", "global_hits", "global_scope_hits"] {
        assert_eq!(forbidden[key], missing[key], "{key}");
    }
    assert_eq!(
        forbidden
            .as_object()
            .map(|o| o.keys().cloned().collect::<Vec<_>>()),
        missing
            .as_object()
            .map(|o| o.keys().cloned().collect::<Vec<_>>()),
    );
}

/// Adversarial: explicit `scopes`, `global=true` and `as_of` are deliberate
/// narrowing or a different read mode, so the stored list must not widen them.
/// The single-project call beside them is the control that the list is live.
#[tokio::test]
async fn explicit_scopes_global_and_as_of_ignore_extra_scopes() {
    let h = harness().await;
    set_extra(&h, &[("default", "shared")]).await;

    let control = query(&h, ROOT_TOKEN, single("repo")).await;
    assert!(paths(&control).contains(&"notes/shared.md".to_string()));

    let scoped = query(
        &h,
        ROOT_TOKEN,
        json!({ "query": "zebra", "scopes": [{ "workspace": "default", "project": "repo" }] }),
    )
    .await;
    assert_eq!(paths(&scoped), vec!["notes/repo.md".to_string()]);

    let as_of = query(
        &h,
        ROOT_TOKEN,
        json!({
            "query": "zebra",
            "workspace": "default",
            "project": "repo",
            "as_of": "2999-01-01T00:00:00Z",
        }),
    )
    .await;
    assert!(
        !paths(&as_of).contains(&"notes/shared.md".to_string()),
        "{as_of}"
    );

    let global = query(&h, ROOT_TOKEN, json!({ "query": "zebra", "global": true })).await;
    assert!(hit_view(&global).is_empty(), "{global}");
    assert!(!global.to_string().contains("\"extra\""), "{global}");
}

/// Adversarial: a Read grant on `default/shared` must not open the
/// same-named restricted `other/shared`. Root, who may read both, is the
/// control that the cross-workspace entry resolves when authorized.
#[tokio::test]
async fn extra_scopes_keep_cross_workspace_isolation() {
    let h = harness().await;
    set_extra(&h, &[("default", "shared"), ("other", "shared")]).await;
    let reader = db_user(&h, "reader", &[h.shared]).await;

    let granted = paths(&query(&h, &reader, single("repo")).await);
    assert!(
        granted.contains(&"notes/shared.md".to_string()),
        "{granted:?}"
    );
    assert!(
        !granted.contains(&"notes/foreign.md".to_string()),
        "a grant in one workspace opened another: {granted:?}"
    );

    let root = hit_view(&query(&h, ROOT_TOKEN, single("repo")).await);
    assert!(
        root.contains(&(
            "notes/foreign.md".into(),
            json!("other"),
            json!("shared"),
            json!("extra"),
        )),
        "{root:?}"
    );
}
