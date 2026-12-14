//! Adversarial and functional MCP integration tests for `similar_existing_pages`
//! on `memory_write_page` creation.

use ai_memory_core::profile::{ProfileEnabled, ProfileSettings};
use ai_memory_core::{
    ActorContext, AgentKind, ApiCredentialId, NewSession, NewUser, ProjectId, SessionId, UserRole,
};
use ai_memory_mcp::AiMemoryServer;
use ai_memory_mcp::auth::{AuthState, require_bearer};
use ai_memory_store::{AccessMode, GrantLevel, Store, TokenPepper, generate_api_key, hash_token};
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

const ROOT_TOKEN: &str = "root-token-similar-pages";
const PEPPER: &str = "pepper-similar-existing-pages-0123456789";

struct MultiProjectHarness {
    http: Router,
    store: Store,
    ws_default: ai_memory_core::WorkspaceId,
    proj_a: ProjectId,
    proj_secret: ProjectId,
    _tmp: TempDir,
}

async fn harness() -> MultiProjectHarness {
    let tmp = TempDir::new().expect("tempdir");
    let store = Store::open(tmp.path()).expect("store");
    let ws_default = store
        .writer
        .get_or_create_workspace("default")
        .await
        .expect("ws default");
    let proj_a = store
        .writer
        .get_or_create_project(ws_default, "proj-a", None)
        .await
        .expect("proj-a");
    let _proj_b = store
        .writer
        .get_or_create_project(ws_default, "proj-b", None)
        .await
        .expect("proj-b");
    let proj_secret = store
        .writer
        .get_or_create_project(ws_default, "proj-secret", None)
        .await
        .expect("proj-secret");
    store
        .writer
        .set_access_mode(proj_secret, AccessMode::Restricted)
        .await
        .expect("restrict proj-secret");

    let ws_other = store
        .writer
        .get_or_create_workspace("ws-two")
        .await
        .expect("ws-two");
    let _ws_two_proj_a = store
        .writer
        .get_or_create_project(ws_other, "proj-a", None)
        .await
        .expect("ws-two/proj-a");

    let wiki = Wiki::new(tmp.path(), store.writer.clone())
        .expect("wiki")
        .with_store_reader(store.reader.clone());
    let server = AiMemoryServer::new(
        store.reader.clone(),
        store.writer.clone(),
        ws_default,
        proj_a,
    )
    .with_wiki(wiki)
    .with_per_user_slots(true)
    .with_profile(ProfileSettings {
        enabled: ProfileEnabled::On,
        ..ProfileSettings::default()
    });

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

    MultiProjectHarness {
        http,
        store,
        ws_default,
        proj_a,
        proj_secret,
        _tmp: tmp,
    }
}

async fn mint_db_user(
    h: &MultiProjectHarness,
    username: &str,
    grants: &[(ProjectId, GrantLevel)],
) -> String {
    let token = generate_api_key().expect("api key");
    let uid = h
        .store
        .writer
        .create_human_user(
            NewUser {
                username: username.to_owned(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .expect("create user");
    h.store
        .writer
        .create_api_credential(
            ApiCredentialId::new(),
            uid,
            "test-key".to_owned(),
            hash_token(&token, &TokenPepper::new(PEPPER)),
            None,
        )
        .await
        .expect("create credential");
    for &(proj, level) in grants {
        h.store
            .writer
            .grant_memory(uid, proj, level, None)
            .await
            .expect("grant");
    }
    token
}

async fn mcp_call(router: &Router, bearer: &str, name: &str, arguments: Value) -> Value {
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
        .header("authorization", format!("Bearer {bearer}"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(Body::from(body.to_string()))
        .expect("mcp req");
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 4_000_000)
        .await
        .expect("body");
    let text = String::from_utf8(bytes.to_vec()).expect("utf8");
    assert!(status.is_success(), "HTTP {status} calling {name}: {text}");
    let v: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("non-JSON: {text}: {e}"));
    if let Some(err) = v.get("error") {
        panic!("JSON-RPC error calling {name}: {err}\nfull: {text}");
    }
    assert!(
        !v.pointer("/result/isError")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        "tool error calling {name}: {text}"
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

#[tokio::test]
async fn creating_new_page_surfaces_capped_same_project_hints_without_directory_pollution() {
    let h = harness().await;

    // Seed 4 overlapping pages in Project A, plus an unrelated page under `notes/`.
    let arch = mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": "architecture/webhook-retries.md",
            "body": "# Webhook Retries\n\nExponential backoff and dead-letter queue for outbound webhooks.\n",
        }),
    )
    .await;
    assert!(
        arch.get("similar_existing_pages").is_none(),
        "first page in empty project must omit similar_existing_pages: {arch}"
    );
    let arch_id = arch["page_id"].as_str().expect("arch page_id").to_owned();

    for (path, body) in [
        (
            "decisions/webhook-backoff.md",
            "# Webhook Retry Backoff\n\nCap retry delay at five minutes.\n",
        ),
        (
            "gotchas/webhook-timeout.md",
            "# Webhook Delivery Timeout\n\nWebhook retry storms happen when timeout exceeds 10s.\n",
        ),
        (
            "notes/webhook-audit.md",
            "# Delivery Audit\n\nLog every outbound webhook HTTP status code.\n",
        ),
        ("notes/alpha.md", "Caching layer uses Redis sliding TTLs.\n"),
    ] {
        mcp_call(
            &h.http,
            ROOT_TOKEN,
            "memory_write_page",
            json!({
                "workspace": "default",
                "project": "proj-a",
                "path": path,
                "body": body,
            }),
        )
        .await;
    }

    // Creating `notes/webhook-retry-policy.md` in Project A surfaces up to 3 hints,
    // including `architecture/webhook-retries.md`, and excludes itself.
    let created = mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": "notes/webhook-retry-policy.md",
            "body": "# Webhook Retry Policy\n\nKeep the same idempotency key across webhook retries.\n",
        }),
    )
    .await;
    let similar = created["similar_existing_pages"]
        .as_array()
        .expect("similar_existing_pages array");
    assert_eq!(similar.len(), 3, "hints must be capped at 3: {similar:?}");
    let created_id = created["page_id"].as_str().expect("created page_id");
    assert!(
        similar.iter().all(|item| {
            item["page_id"].as_str() != Some(created_id)
                && item["path"].as_str() != Some("notes/webhook-retry-policy.md")
                && item["rank"].as_f64().is_some_and(f64::is_finite)
        }),
        "hints must have valid fields and never include the newly created page: {similar:?}"
    );
    let arch_hint = similar
        .iter()
        .find(|item| item["path"].as_str() == Some("architecture/webhook-retries.md"))
        .expect("architecture/webhook-retries.md must appear in top-3 hints");
    assert_eq!(arch_hint["page_id"].as_str(), Some(arch_id.as_str()));
    assert_eq!(arch_hint["title"].as_str(), Some("Webhook Retries"));

    // Directory-prefix non-pollution: `notes/beta.md` without an explicit title or H1
    // derives its seed from the file stem ("beta") + prose, NOT "notes", so it does
    // not falsely match `notes/alpha.md` or `notes/webhook-retry-policy.md`.
    let unrelated_note = mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": "notes/beta.md",
            "body": "Structured logging writes newline-delimited JSON to stderr.\n",
        }),
    )
    .await;
    assert!(
        unrelated_note.get("similar_existing_pages").is_none(),
        "notes/beta.md must not match other notes/* pages on directory prefix: {unrelated_note}"
    );
}

#[tokio::test]
async fn adversarial_cross_project_cross_workspace_and_restricted_project_isolation() {
    let h = harness().await;
    let alice_token = mint_db_user(&h, "alice", &[(h.proj_a, GrantLevel::Write)]).await;
    let secret_writer =
        mint_db_user(&h, "secret-writer", &[(h.proj_secret, GrantLevel::Write)]).await;

    // Seed identical "# Webhook Retry Policy" pages in:
    // 1) sibling Project B (`default/proj-b`)
    // 2) restricted `default/proj-secret`
    // 3) foreign Workspace 2 (`ws-two/proj-a`)
    mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-b",
            "path": "architecture/webhook-retries.md",
            "body": "# Webhook Retry Policy\n\nForeign project B secret retry design.\n",
        }),
    )
    .await;
    mcp_call(
        &h.http,
        &secret_writer,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-secret",
            "path": "architecture/webhook-retries.md",
            "body": "# Webhook Retry Policy\n\nRestricted project confidential retry design.\n",
        }),
    )
    .await;
    mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_write_page",
        json!({
            "workspace": "ws-two",
            "project": "proj-a",
            "path": "architecture/webhook-retries.md",
            "body": "# Webhook Retry Policy\n\nForeign workspace 2 retry design.\n",
        }),
    )
    .await;

    // Also place an internal `_slots/` page inside `default/proj-a` with the same terms.
    mcp_call(
        &h.http,
        &alice_token,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": "_slots/focus.md",
            "body": "# Webhook Retry Policy\n\nCurrent slot focus.\n",
        }),
    )
    .await;

    // Alice creates `notes/webhook-retry-policy.md` in `default/proj-a`:
    // NO cross-project, cross-workspace, restricted-project, or `_slots/` hint may leak!
    let first_in_a = mcp_call(
        &h.http,
        &alice_token,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": "notes/webhook-retry-policy.md",
            "body": "# Webhook Retry Policy\n\nProject A retry design.\n",
        }),
    )
    .await;
    assert!(
        first_in_a.get("similar_existing_pages").is_none(),
        "foreign/restricted/internal pages must never leak into proj-a hints: {first_in_a}"
    );
    let first_id = first_in_a["page_id"].as_str().expect("first_id").to_owned();

    // Positive control: Alice creates a second page in `default/proj-a` -> sees ONLY `proj-a`'s page.
    let second_in_a = mcp_call(
        &h.http,
        &alice_token,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": "decisions/webhook-retry-adr.md",
            "body": "# Webhook Retry Policy ADR\n\nStandardize Project A webhook retries.\n",
        }),
    )
    .await;
    let hints = second_in_a["similar_existing_pages"]
        .as_array()
        .expect("same-project positive control must return similar_existing_pages");
    assert_eq!(
        hints.len(),
        1,
        "only proj-a's durable page may appear: {hints:?}"
    );
    assert_eq!(hints[0]["page_id"].as_str(), Some(first_id.as_str()));
    assert_eq!(
        hints[0]["path"].as_str(),
        Some("notes/webhook-retry-policy.md")
    );
}

#[tokio::test]
async fn overwrites_expected_page_id_sessions_profiles_and_restore_omit_similar_existing_pages() {
    let h = harness().await;
    let alice_token = mint_db_user(&h, "alice", &[(h.proj_a, GrantLevel::Write)]).await;

    // Seed an existing durable page in Project A.
    mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": "architecture/webhook-retries.md",
            "body": "# Webhook Retries\n\nCanonical webhook retry architecture.\n",
        }),
    )
    .await;

    // 1. Fresh creation with `create_only: true` DOES surface `similar_existing_pages` (control).
    let created = mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": "notes/webhook-retry-policy.md",
            "body": "# Webhook Retry Policy\n\nInitial draft.\n",
            "create_only": true,
        }),
    )
    .await;
    assert!(
        created["similar_existing_pages"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "fresh create_only page must surface similar_existing_pages: {created}"
    );

    // 2. Unconditional overwrite of an existing live page omits `similar_existing_pages`.
    let overwritten = mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": "notes/webhook-retry-policy.md",
            "body": "# Webhook Retry Policy\n\nSecond revision via unconditional overwrite.\n",
        }),
    )
    .await;
    assert!(
        overwritten.get("similar_existing_pages").is_none(),
        "unconditional overwrite must omit similar_existing_pages: {overwritten}"
    );
    let v2_id = overwritten["page_id"].as_str().expect("v2 page_id");

    // 3. Conditional update with `expected_page_id` omits `similar_existing_pages`.
    let conditional = mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": "notes/webhook-retry-policy.md",
            "body": "# Webhook Retry Policy\n\nThird revision via expected_page_id.\n",
            "expected_page_id": v2_id,
        }),
    )
    .await;
    assert!(
        conditional.get("similar_existing_pages").is_none(),
        "expected_page_id update must omit similar_existing_pages: {conditional}"
    );
    let v3_checkpoint = conditional["checkpoint"]
        .as_str()
        .expect("v3 checkpoint")
        .to_owned();

    // 4. Writing `sessions/<uuid>.md` (both with `session_id` and without `session_id`) omits hints.
    let sid = SessionId::new();
    h.store
        .writer
        .begin_session(NewSession {
            id: sid,
            workspace_id: h.ws_default,
            project_id: h.proj_a,
            agent_kind: AgentKind::ClaudeCode,
            cwd: None,
            actor_user: None,
            occurred_at: None,
            origin: None,
            lineage: None,
        })
        .await
        .expect("begin session");
    let session_written = mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": format!("sessions/{sid}.md"),
            "body": "# Webhook Retry Policy\n\nSession summary mentioning webhook retries.\n",
            "session_id": sid.to_string(),
        }),
    )
    .await;
    assert!(
        session_written.get("similar_existing_pages").is_none(),
        "session page write must omit similar_existing_pages: {session_written}"
    );

    let unlinked_session_path = mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_write_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": format!("sessions/{}.md", SessionId::new()),
            "body": "# Webhook Retry Policy\n\nManual file under sessions/.\n",
        }),
    )
    .await;
    assert!(
        unlinked_session_path
            .get("similar_existing_pages")
            .is_none(),
        "sessions/* path without session_id must also omit similar_existing_pages: {unlinked_session_path}"
    );

    // 5. Writing `scope: "profile"` omits `similar_existing_pages` even when two profile entries overlap.
    mcp_call(
        &h.http,
        &alice_token,
        "memory_write_page",
        json!({
            "scope": "profile",
            "path": "webhook-retries-1.md",
            "body": "# Webhook Retry Policy\n\nAlways use idempotency keys.\n",
        }),
    )
    .await;
    let profile_second = mcp_call(
        &h.http,
        &alice_token,
        "memory_write_page",
        json!({
            "scope": "profile",
            "path": "webhook-retries-2.md",
            "body": "# Webhook Retry Policy\n\nPrefer exponential backoff.\n",
        }),
    )
    .await;
    assert!(
        profile_second.get("similar_existing_pages").is_none(),
        "scope: profile write must omit similar_existing_pages: {profile_second}"
    );

    // 6. Deleting `notes/webhook-retry-policy.md` and restoring it via `memory_restore_page`
    // omits `similar_existing_pages` even though the path is absent at restore time.
    mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_delete_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": "notes/webhook-retry-policy.md",
        }),
    )
    .await;
    let restored = mcp_call(
        &h.http,
        ROOT_TOKEN,
        "memory_restore_page",
        json!({
            "workspace": "default",
            "project": "proj-a",
            "path": "notes/webhook-retry-policy.md",
            "rev": v3_checkpoint,
        }),
    )
    .await;
    assert_eq!(
        restored["restored_from"].as_str(),
        Some(v3_checkpoint.as_str())
    );
    assert!(
        restored.get("similar_existing_pages").is_none(),
        "memory_restore_page must never attach similar_existing_pages: {restored}"
    );
}
