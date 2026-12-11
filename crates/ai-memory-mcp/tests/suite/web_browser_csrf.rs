//! The built-in browser write routes sit behind `require_dual_auth`, so a
//! cookie session must present the CSRF header/cookie pair on every POST.
//! This composes the real web router with the real auth layer: the
//! human-auth unit tests cover the middleware in isolation, and the
//! management-form test covers a different mount. A wiring change that
//! mounts `web.protected` without the layer would leave that pair untested.

use ai_memory_core::{AgentKind, NewSession, NewUser, SessionId, UserRole};
use ai_memory_mcp::{
    HumanAuthRuntime, auth::AuthState, human_auth::LoginLimiter, require_dual_auth,
};
use ai_memory_store::{Store, hash_session_secret};
use ai_memory_web::{Recall, WebMountSpec, split_web_routers};
use ai_memory_wiki::Wiki;
use axum::{Router, body::Body, http::Request, http::StatusCode, middleware};
use serde_json::json;
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

struct Browser {
    cookie: String,
    csrf: String,
}

async fn fixture() -> (TempDir, Router, Browser) {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone())
        .unwrap()
        .with_store_reader(store.reader.clone());
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let app = store
        .writer
        .get_or_create_project(ws, "app", None)
        .await
        .unwrap();
    // The browser compose route only sends to an agent with a registered
    // session in the recipient project, so the control request can reach the
    // handler and succeed rather than being rejected as an unknown recipient.
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: SessionId::from_native("11111111-1111-4111-8111-111111111111"),
            workspace_id: ws,
            project_id: app,
            agent_kind: AgentKind::Codex,
            cwd: None,
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();

    let phc = ai_memory_store::password::hash_password("password-for-test".into())
        .await
        .unwrap();
    let user = store
        .writer
        .create_human_user(
            NewUser {
                username: "root".into(),
                name: None,
                email: None,
            },
            UserRole::Root,
            Some(phc.clone()),
            false,
        )
        .await
        .unwrap();
    let secret = ai_memory_store::web_sessions::generate_session_secret().unwrap();
    let csrf = ai_memory_store::web_sessions::generate_csrf_secret().unwrap();
    store
        .writer
        .issue_web_session(
            user,
            phc,
            UserRole::Root,
            false,
            hash_session_secret(&secret),
            hash_session_secret(&csrf),
        )
        .await
        .unwrap();

    let auth = Arc::new(
        AuthState::new(Some("root-bearer".into())).with_human(HumanAuthRuntime {
            reader: store.reader.clone(),
            writer: store.writer.clone(),
            recovery_token_hash: None,
            root_username: "root".into(),
            root_name: None,
            root_email: None,
            reserved_passwords: vec![],
            trusted_proxy_cidrs: vec![],
            limiter: Arc::new(LoginLimiter::default()),
        }),
    );

    let web = split_web_routers(
        true,
        store.reader.clone(),
        wiki,
        WebMountSpec {
            enable_api: false,
            web_ui_dir: None,
            cors_origins: &[],
            web_slug: "",
            base_href: "/",
            base_path: "",
            trusted_proxy_identity: false,
            recall: Recall::default(),
            runtime: None,
            health: None,
        },
    )
    .expect("builtin web router");

    let router = web
        .protected
        .layer(middleware::from_fn_with_state(auth, require_dual_auth));
    (
        tmp,
        router,
        Browser {
            cookie: format!("ai_memory_session={secret}; ai_memory_csrf={csrf}"),
            csrf,
        },
    )
}

fn compose(browser: &Browser, csrf: bool) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/messages")
        .header("content-type", "application/json")
        .header("x-ai-memory-ui", "1")
        .header("cookie", &browser.cookie);
    if csrf {
        builder = builder.header("x-csrf-token", &browser.csrf);
    }
    builder
        .body(Body::from(
            json!({
                "from_workspace": "default",
                "from_project": "app",
                "to_workspace": "default",
                "to_project": "app",
                "to_agent": "codex",
                "subject": "hello",
                "body": "world"
            })
            .to_string(),
        ))
        .unwrap()
}

#[tokio::test]
async fn browser_write_without_csrf_is_refused_and_the_pair_is_the_control() {
    let (_tmp, app, browser) = fixture().await;

    let refused = app.clone().oneshot(compose(&browser, false)).await.unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let body = axum::body::to_bytes(refused.into_body(), 4096)
        .await
        .unwrap();
    assert!(
        String::from_utf8_lossy(&body).contains("csrf"),
        "the refusal must be the CSRF check, not the route: {body:?}"
    );

    let accepted = app.oneshot(compose(&browser, true)).await.unwrap();
    assert_eq!(
        accepted.status(),
        StatusCode::CREATED,
        "the matching header/cookie pair must reach the handler and send the message"
    );
}
