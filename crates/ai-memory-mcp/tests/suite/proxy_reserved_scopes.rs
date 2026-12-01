//! Adversarial tests for `GHSA-v4vw-rf7v-cxgf`: non-root trusted-proxy callers
//! must be refused writes/mutations to reserved shared scopes (`default/_global`,
//! `<ws>/_profile`) and private profile scopes (`_profile.<user_id>`), while
//! keeping reads on shared scopes and writes on ordinary open projects, and
//! admitting root-matched proxy identities and the static root bearer.

use std::sync::Arc;

use ai_memory_core::profile::{
    EffectiveProfileShare, ProfileEnabled, ProfileSettings, ProfileShare,
    WORKSPACE_PROFILE_PROJECT, user_profile_project,
};
use ai_memory_core::{ActorContext, NewUser, UserRole};
use ai_memory_mcp::AiMemoryServer;
use ai_memory_mcp::auth::{AuthState, require_bearer};
use ai_memory_mcp::messages::{self, MessageState};
use ai_memory_store::{Store, create_global_scope, create_profile_scope};
use ai_memory_wiki::Wiki;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const ROOT_TOKEN: &str = "the-root-token";
const PROXY_TOKEN: &str = "the-proxy-token";
const ISSUER: &str = "https://idp.example";
const ROOT_SUB: &str = "oidc-subject-root";
const BOB_SUB: &str = "oidc-subject-bob";

async fn try_mcp_call(
    router: &Router,
    name: &str,
    arguments: Value,
    headers: &[(&str, &str)],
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
        .header("accept", "application/json, text/event-stream");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = router
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).expect("mcp req"))
        .await
        .expect("oneshot");
    let bytes = axum::body::to_bytes(resp.into_body(), 4_000_000)
        .await
        .expect("body");
    let text = String::from_utf8(bytes.to_vec()).expect("utf8");
    let v: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("non-JSON: {text}: {e}"));
    if let Some(err) = v.get("error") {
        return Err(err["message"].as_str().unwrap_or(&text).to_string());
    }
    if v["result"]["isError"].as_bool() == Some(true) {
        let msg = v["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or(&text)
            .to_string();
        return Err(msg);
    }
    Ok(v["result"].clone())
}

#[tokio::test]
async fn non_root_proxy_user_cannot_mutate_global_or_profile_scopes() {
    let tmp = TempDir::new().expect("tempdir");
    let store = Store::open(tmp.path()).expect("store");
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .expect("ws");
    let scratch = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .expect("scratch");
    let _global = create_global_scope(&store.writer).await.expect("global");
    let _ws_profile = store
        .writer
        .get_or_create_project(ws, WORKSPACE_PROFILE_PROJECT, None)
        .await
        .expect("ws_profile");
    let alice = store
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
        .expect("alice");
    let _alice_profile = create_profile_scope(
        &store.reader,
        &store.writer,
        EffectiveProfileShare::User,
        ws,
        Some(alice),
    )
    .await
    .expect("alice_profile");
    let alice_profile_name = user_profile_project(alice);

    let wiki = Wiki::new(tmp.path(), store.writer.clone()).expect("wiki");
    let server = AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, scratch)
        .with_wiki(wiki.clone())
        .with_trusted_proxy_identity(true)
        .with_profile(ProfileSettings {
            enabled: ProfileEnabled::On,
            share: ProfileShare::Workspace,
            ..ProfileSettings::default()
        });

    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    let msg_router = messages::router(MessageState {
        reader: store.reader.clone(),
        writer: store.writer.clone(),
        wiki,
        trusted_proxy_identity: true,
    });

    let auth_state = AuthState::new(Some(ROOT_TOKEN.to_string()))
        .with_root_actor(ActorContext {
            issuer: Some(ISSUER.to_string()),
            sub: Some(ROOT_SUB.to_string()),
            ..ActorContext::default()
        })
        .with_trusted_proxy_bearer(PROXY_TOKEN);

    let router = Router::new()
        .nest_service("/mcp", service)
        .merge(msg_router)
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(auth_state),
            require_bearer,
        ));

    let root_bearer_headers = [("authorization", format!("Bearer {ROOT_TOKEN}"))];
    let root_bearer: Vec<(&str, &str)> = root_bearer_headers
        .iter()
        .map(|(k, v)| (*k, v.as_str()))
        .collect();

    let proxy_auth = format!("Bearer {PROXY_TOKEN}");
    let bob_proxy = [
        ("authorization", proxy_auth.as_str()),
        ("x-memory-actor-issuer", ISSUER),
        ("x-memory-actor-sub", BOB_SUB),
    ];
    let root_proxy = [
        ("authorization", proxy_auth.as_str()),
        ("x-memory-actor-issuer", ISSUER),
        ("x-memory-actor-sub", ROOT_SUB),
    ];

    // Seed readable pages in default/_global and default/_profile as static root.
    let seeded_global = try_mcp_call(
        &router,
        "memory_write_page",
        json!({
            "scope": "global",
            "path": "prefs/style.md",
            "title": "Style",
            "body": "Use explicit types everywhere.",
        }),
        &root_bearer,
    )
    .await
    .expect("root writes global seed");
    let seeded_text = seeded_global["content"][0]["text"]
        .as_str()
        .expect("seed text");
    let seeded_json: Value = serde_json::from_str(seeded_text).expect("seed json");
    let global_page_id = seeded_json["page_id"]
        .as_str()
        .expect("page_id")
        .to_string();

    try_mcp_call(
        &router,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": WORKSPACE_PROFILE_PROJECT,
            "path": "profile/team.md",
            "title": "Team defaults",
            "body": "Run clippy before pushing.",
        }),
        &root_bearer,
    )
    .await
    .expect("root writes workspace profile seed");

    // --- Adversarial cases: non-root proxied user is refused every mutation ---
    let write_attempts: Vec<(&str, Value)> = vec![
        (
            "scope=global",
            json!({
                "scope": "global",
                "path": "prefs/hijack.md",
                "title": "Hijack",
                "body": "malicious global default",
            }),
        ),
        (
            "explicit default/_global",
            json!({
                "workspace": "default",
                "project": "_global",
                "path": "prefs/hijack2.md",
                "title": "Hijack 2",
                "body": "malicious global default",
            }),
        ),
        (
            "explicit default/_profile",
            json!({
                "workspace": "default",
                "project": WORKSPACE_PROFILE_PROJECT,
                "path": "profile/hijack.md",
                "title": "Hijack profile",
                "body": "malicious workspace profile",
            }),
        ),
        (
            "scope=profile",
            json!({
                "scope": "profile",
                "path": "profile/hijack-scope.md",
                "title": "Hijack scope profile",
                "body": "malicious profile write",
            }),
        ),
        (
            "explicit private profile _profile.<alice>",
            json!({
                "workspace": "default",
                "project": alice_profile_name,
                "path": "profile/squat.md",
                "title": "Squat",
                "body": "malicious private profile write",
            }),
        ),
    ];
    for (label, args) in write_attempts {
        let err = try_mcp_call(&router, "memory_write_page", args, &bob_proxy)
            .await
            .expect_err(&format!("non-root proxy must be refused write ({label})"));
        assert!(
            err.to_lowercase().contains("not authorized")
                || err.to_lowercase().contains("reserved")
                || err.to_lowercase().contains("global scope")
                || err.to_lowercase().contains("profile"),
            "unexpected refusal message for {label}: {err}"
        );
    }

    // memory_patch_page on default/_global (both scope="global" and explicit)
    for (label, args) in [
        (
            "patch scope=global",
            json!({
                "scope": "global",
                "path": "prefs/style.md",
                "expected_page_id": global_page_id,
                "edits": [{ "old_text": "explicit", "new_text": "poisoned" }],
            }),
        ),
        (
            "patch explicit default/_global",
            json!({
                "workspace": "default",
                "project": "_global",
                "path": "prefs/style.md",
                "expected_page_id": global_page_id,
                "edits": [{ "old_text": "explicit", "new_text": "poisoned" }],
            }),
        ),
    ] {
        try_mcp_call(&router, "memory_patch_page", args, &bob_proxy)
            .await
            .expect_err(&format!("non-root proxy must be refused {label}"));
    }

    // memory_write_pages_batch on default/_global
    try_mcp_call(
        &router,
        "memory_write_pages_batch",
        json!({
            "workspace": "default",
            "project": "_global",
            "pages": [{
                "path": "prefs/batch.md",
                "title": "Batch",
                "body": "poisoned batch",
            }],
        }),
        &bob_proxy,
    )
    .await
    .expect_err("non-root proxy must be refused memory_write_pages_batch on default/_global");

    // memory_delete_page on default/_global
    try_mcp_call(
        &router,
        "memory_delete_page",
        json!({
            "workspace": "default",
            "project": "_global",
            "path": "prefs/style.md",
        }),
        &bob_proxy,
    )
    .await
    .expect_err("non-root proxy must be refused memory_delete_page on default/_global");

    // memory_resolve_write_target on default/_global
    try_mcp_call(
        &router,
        "memory_resolve_write_target",
        json!({
            "workspace": "default",
            "project": "_global",
        }),
        &bob_proxy,
    )
    .await
    .expect_err("non-root proxy must be refused memory_resolve_write_target on default/_global");

    // POST /messages/send targeting default/_global -> 403 Forbidden
    let msg_req = Request::builder()
        .method("POST")
        .uri("/messages/send")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("authorization", proxy_auth.as_str())
        .header("x-memory-actor-issuer", ISSUER)
        .header("x-memory-actor-sub", BOB_SUB)
        .body(Body::from(
            json!({
                "from_workspace": "default",
                "from_project": "scratch",
                "to_workspace": "default",
                "to_project": "_global",
                "body": "poisoned broadcast message",
            })
            .to_string(),
        ))
        .expect("msg req");
    let msg_resp = router.clone().oneshot(msg_req).await.expect("oneshot");
    assert_eq!(
        msg_resp.status(),
        StatusCode::FORBIDDEN,
        "non-root proxy must get 403 on POST /messages/send to default/_global"
    );

    // --- Legitimate controls ---
    // 1. Non-root proxy can read default/_global and default/_profile
    try_mcp_call(
        &router,
        "memory_read_page",
        json!({
            "scope": "global",
            "path": "prefs/style.md",
        }),
        &bob_proxy,
    )
    .await
    .expect("control: non-root proxy reads default/_global");

    try_mcp_call(
        &router,
        "memory_read_page",
        json!({
            "workspace": "default",
            "project": WORKSPACE_PROFILE_PROJECT,
            "path": "profile/team.md",
        }),
        &bob_proxy,
    )
    .await
    .expect("control: non-root proxy reads default/_profile");

    // 2. Non-root proxy can write an ordinary open project
    try_mcp_call(
        &router,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "scratch",
            "path": "notes/bob.md",
            "title": "Bob note",
            "body": "Ordinary project write succeeds.",
        }),
        &bob_proxy,
    )
    .await
    .expect("control: non-root proxy writes ordinary open project");

    // 3. Root-matched proxy identity can write default/_global and default/_profile
    try_mcp_call(
        &router,
        "memory_write_page",
        json!({
            "scope": "global",
            "path": "prefs/root-proxy.md",
            "title": "Root proxy global",
            "body": "Root-matched proxy identity may write _global.",
        }),
        &root_proxy,
    )
    .await
    .expect("control: root-matched proxy writes _global");

    try_mcp_call(
        &router,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": WORKSPACE_PROFILE_PROJECT,
            "path": "profile/root-proxy.md",
            "title": "Root proxy profile",
            "body": "Root-matched proxy identity may write _profile.",
        }),
        &root_proxy,
    )
    .await
    .expect("control: root-matched proxy writes _profile");

    // 4. Static root bearer can write default/_global and default/_profile
    try_mcp_call(
        &router,
        "memory_write_page",
        json!({
            "scope": "global",
            "path": "prefs/static-root.md",
            "title": "Static root global",
            "body": "Static root bearer may write _global.",
        }),
        &root_bearer,
    )
    .await
    .expect("control: static root bearer writes _global");

    try_mcp_call(
        &router,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": WORKSPACE_PROFILE_PROJECT,
            "path": "profile/static-root.md",
            "title": "Static root profile",
            "body": "Static root bearer may write _profile.",
        }),
        &root_bearer,
    )
    .await
    .expect("control: static root bearer writes _profile");
}

/// GHSA-v4vw-rf7v-cxgf read-side sibling: a non-root trusted-proxy caller
/// (`ScopeCaller::ProxyUser`) must see zero pages from any private per-operator
/// profile (`default/_profile.<alice_id>`) across `memory_query(global=true)`,
/// `memory_query(scopes=...)`, `memory_recent`, `memory_read_page`
/// (`include_related=true` link walk, explicit name, and `project_id`), while
/// still reading shared scopes (`scope="profile"` on `default/_profile`) and
/// ordinary open projects, and while `alice`, `root_proxy`, and `root_bearer`
/// retain full read access to `default/_profile.<alice_id>`.
#[tokio::test]
async fn non_root_proxy_user_cannot_read_private_profiles_across_mcp_surfaces() {
    let tmp = TempDir::new().expect("tempdir");
    let store = Store::open(tmp.path()).expect("store");
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .expect("ws");
    let scratch = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .expect("scratch");
    let _global = create_global_scope(&store.writer).await.expect("global");
    let _ws_profile = store
        .writer
        .get_or_create_project(ws, WORKSPACE_PROFILE_PROJECT, None)
        .await
        .expect("ws_profile");
    let alice = store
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
        .expect("alice");
    let pepper = ai_memory_store::TokenPepper::new("proxy-test-pepper");
    let alice_key = "amk_alice_test_secret_credential_key_0123456789";
    let alice_hash = ai_memory_store::hash_token(alice_key, &pepper);
    store
        .writer
        .create_api_credential(
            ai_memory_core::ApiCredentialId::new(),
            alice,
            "alice-cli".into(),
            alice_hash,
            None,
        )
        .await
        .expect("alice api key");
    let alice_profile = create_profile_scope(
        &store.reader,
        &store.writer,
        EffectiveProfileShare::User,
        ws,
        Some(alice),
    )
    .await
    .expect("alice_profile");
    let alice_profile_name = user_profile_project(alice);

    // Enable `default_global` on the server's active-project pointer so an
    // unscoped `memory_recent` exercises `recent_pages_global` for every caller.
    let active_project =
        ai_memory_core::ActiveProject::with_mode(ai_memory_core::ActiveProjectMode::Single);
    active_project.set_for(&ai_memory_core::ActorKey::default(), ws, scratch, true);

    let wiki = Wiki::new(tmp.path(), store.writer.clone()).expect("wiki");
    let server = AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, scratch)
        .with_wiki(wiki)
        .with_active_project(active_project)
        .with_trusted_proxy_identity(true)
        .with_profile(ProfileSettings {
            enabled: ProfileEnabled::On,
            share: ProfileShare::Workspace,
            ..ProfileSettings::default()
        });

    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    let auth_state = AuthState::new(Some(ROOT_TOKEN.to_string()))
        .with_multiuser(pepper, store.reader.clone(), store.writer.clone())
        .with_root_actor(ActorContext {
            issuer: Some(ISSUER.to_string()),
            sub: Some(ROOT_SUB.to_string()),
            ..ActorContext::default()
        })
        .with_trusted_proxy_bearer(PROXY_TOKEN);

    let router =
        Router::new()
            .nest_service("/mcp", service)
            .layer(axum::middleware::from_fn_with_state(
                Arc::new(auth_state),
                require_bearer,
            ));

    let root_auth = format!("Bearer {ROOT_TOKEN}");
    let root_bearer = [("authorization", root_auth.as_str())];
    let alice_auth = format!("Bearer {alice_key}");
    let alice_bearer = [("authorization", alice_auth.as_str())];
    let proxy_auth = format!("Bearer {PROXY_TOKEN}");
    let bob_proxy = [
        ("authorization", proxy_auth.as_str()),
        ("x-memory-actor-issuer", ISSUER),
        ("x-memory-actor-sub", BOB_SUB),
    ];
    let root_proxy = [
        ("authorization", proxy_auth.as_str()),
        ("x-memory-actor-issuer", ISSUER),
        ("x-memory-actor-sub", ROOT_SUB),
    ];

    // Seed `scratch`, a shared workspace profile entry, and Alice's private
    // profile entry (which links back to `scratch`, exercising incoming
    // backlink filtering in `related_walk` without echoing Alice's project
    // name in `scratch`'s own body).
    try_mcp_call(
        &router,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "scratch",
            "path": "notes/index.md",
            "title": "Scratch Index",
            "body": "# Scratch Index\n\nsharedsearchneedle open team notes.",
        }),
        &root_bearer,
    )
    .await
    .expect("root writes scratch seed");

    try_mcp_call(
        &router,
        "memory_write_page",
        json!({
            "scope": "profile",
            "path": "tools/team.md",
            "title": "Team Tooling",
            "body": "# Team Tooling\n\nUse cargo nextest.",
        }),
        &root_bearer,
    )
    .await
    .expect("root writes shared workspace profile");

    try_mcp_call(
        &router,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": alice_profile_name,
            "path": "profile/secret.md",
            "title": "Alice Secret",
            "body": "# Alice Secret\n\nalicesecretprofiletoken sharedsearchneedle [[default/scratch:notes/index.md]].",
        }),
        &alice_bearer,
    )
    .await
    .expect("alice writes her private profile");

    // 1. memory_query(global=true): bob_proxy sees `scratch`, NEVER `_profile.<alice>`.
    let global_res = try_mcp_call(
        &router,
        "memory_query",
        json!({ "query": "sharedsearchneedle", "global": true }),
        &bob_proxy,
    )
    .await
    .expect("bob_proxy global query");
    let global_json: Value =
        serde_json::from_str(global_res["content"][0]["text"].as_str().unwrap()).unwrap();
    let global_projects: Vec<&str> = global_json["global_hits"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["project_name"].as_str())
        .collect();
    assert_eq!(global_projects, vec!["scratch"]);
    assert!(!global_res.to_string().contains("alicesecretprofiletoken"));

    let secret_only = try_mcp_call(
        &router,
        "memory_query",
        json!({ "query": "alicesecretprofiletoken", "global": true }),
        &bob_proxy,
    )
    .await
    .expect("bob_proxy secret global query");
    let secret_json: Value =
        serde_json::from_str(secret_only["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        secret_json["global_hits"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "bob_proxy must get zero hits for alice's private profile token: {secret_json}"
    );

    // 2. memory_query(scopes=[...]) naming `_profile.<alice>` is refused.
    try_mcp_call(
        &router,
        "memory_query",
        json!({
            "query": "sharedsearchneedle",
            "scopes": [{ "workspace": "default", "project": alice_profile_name }],
        }),
        &bob_proxy,
    )
    .await
    .expect_err("bob_proxy must be refused explicit scope query on _profile.<alice>");

    // 3. memory_recent (cross-project via default_global): zero `_profile.<alice>` hits.
    let recent_res = try_mcp_call(&router, "memory_recent", json!({ "limit": 20 }), &bob_proxy)
        .await
        .expect("bob_proxy memory_recent");
    let recent_json: Value =
        serde_json::from_str(recent_res["content"][0]["text"].as_str().unwrap()).unwrap();
    let recent_projects: Vec<&str> = recent_json["global_hits"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["project_name"].as_str())
        .collect();
    assert!(
        !recent_projects.contains(&alice_profile_name.as_str()),
        "bob_proxy recent_pages_global leaked private profile: {recent_projects:?}"
    );
    assert!(recent_projects.contains(&"scratch"));

    // 4. related_walk (`include_related: true` from `scratch`): omits `_profile.<alice>`.
    let walk_res = try_mcp_call(
        &router,
        "memory_read_page",
        json!({
            "workspace": "default",
            "project": "scratch",
            "path": "notes/index.md",
            "include_related": true,
        }),
        &bob_proxy,
    )
    .await
    .expect("bob_proxy reads scratch index with related_walk");
    let walk_json: Value =
        serde_json::from_str(walk_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        walk_json["related"].as_array().is_none_or(Vec::is_empty),
        "bob_proxy related_walk leaked private profile: {walk_json}"
    );

    // 5. Direct `memory_read_page` on `_profile.<alice>` (by name and by project_id): refused.
    for args in [
        json!({
            "workspace": "default",
            "project": alice_profile_name,
            "path": "profile/secret.md",
        }),
        json!({
            "workspace": "default",
            "project_id": alice_profile.project_id.to_string(),
            "path": "profile/secret.md",
        }),
    ] {
        try_mcp_call(&router, "memory_read_page", args, &bob_proxy)
            .await
            .expect_err("bob_proxy must be refused direct read on _profile.<alice>");
    }

    // 6. Controls: `bob_proxy` CAN read shared `scope: "profile"` in both path and query modes.
    for args in [
        json!({ "scope": "profile", "path": "tools/team.md" }),
        json!({ "scope": "profile", "query": "nextest" }),
    ] {
        let shared = try_mcp_call(&router, "memory_read_page", args, &bob_proxy)
            .await
            .expect("control: bob_proxy reads shared workspace profile via scope=profile");
        let shared_json: Value =
            serde_json::from_str(shared["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(shared_json["path"], "profile/tools/team.md");
    }

    // 7. Controls: `alice`, `root_proxy`, and `root_bearer` all read `_profile.<alice>`
    //    directly, in `memory_query(global=true)`, `memory_recent`, and `related_walk`.
    for (who, headers) in [
        ("alice", &alice_bearer[..]),
        ("root_proxy", &root_proxy[..]),
        ("root_bearer", &root_bearer[..]),
    ] {
        let direct = try_mcp_call(
            &router,
            "memory_read_page",
            json!({
                "workspace": "default",
                "project": alice_profile_name,
                "path": "profile/secret.md",
            }),
            headers,
        )
        .await
        .unwrap_or_else(|e| panic!("control: {who} must read _profile.<alice>: {e}"));
        assert!(direct.to_string().contains("alicesecretprofiletoken"));

        let g = try_mcp_call(
            &router,
            "memory_query",
            json!({ "query": "alicesecretprofiletoken", "global": true }),
            headers,
        )
        .await
        .expect("control global query");
        let g_json: Value =
            serde_json::from_str(g["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(g_json["global_hits"].as_array().unwrap().len(), 1, "{who}");

        let r = try_mcp_call(&router, "memory_recent", json!({ "limit": 20 }), headers)
            .await
            .expect("control memory_recent");
        let r_json: Value =
            serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
        let r_projects: Vec<&str> = r_json["global_hits"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|h| h["project_name"].as_str())
            .collect();
        assert!(
            r_projects.contains(&alice_profile_name.as_str()),
            "control: {who} memory_recent sees _profile.<alice>: {r_projects:?}"
        );

        let w = try_mcp_call(
            &router,
            "memory_read_page",
            json!({
                "workspace": "default",
                "project": "scratch",
                "path": "notes/index.md",
                "include_related": true,
            }),
            headers,
        )
        .await
        .expect("control related_walk");
        let w_json: Value =
            serde_json::from_str(w["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            w_json["related"][0]["project"], alice_profile_name,
            "control: {who} related_walk sees _profile.<alice>"
        );
    }
}
