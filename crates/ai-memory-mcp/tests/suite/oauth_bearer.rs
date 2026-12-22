//! OAuth access tokens on `/mcp` only (#2950). The routers are mounted the way
//! `mount_machine_routes` does it: `require_mcp_bearer` on the `/mcp` service,
//! `require_bearer` on everything else, optionally under a base path.

use std::sync::Arc;

use ai_memory_core::{
    ActorContext, ApiCredentialId, AuthLevel, NewUser, OAUTH_ACCESS_TOKEN_PREFIX,
    OAUTH_CODE_PREFIX, OAUTH_REFRESH_TOKEN_PREFIX, UserRole,
};
use ai_memory_mcp::auth::{AuthState, OAuthBearer, require_bearer, require_mcp_bearer};
use ai_memory_mcp::{identity, require_dual_auth};
use ai_memory_store::{
    CodeBinding, ExchangeOutcome, NewAuthorizationCode, NewTokenPair, OAuthSignIn, SignInProof,
    Store, TokenPepper, generate_api_key, generate_oauth_secret, hash_session_secret, hash_token,
};
use axum::body::Body;
use axum::extract::Extension;
use axum::http::{Request, StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::routing::get;
use axum::{Router, response::Response};
use tempfile::TempDir;
use tower::ServiceExt;

pub(super) const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
pub(super) const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const RESOURCE: &str = "https://m.example/mcp";
const METADATA: &str = "https://m.example/.well-known/oauth-protected-resource/mcp";
const ROOT: &str = "root-bearer-for-oauth-tests";
const PROXY: &str = "proxy-bearer-for-oauth-tests";
const PLAIN_CHALLENGE: &str = "Bearer realm=\"ai-memory\", error=\"invalid_token\"";
const OAUTH_CHALLENGE: &str = "Bearer realm=\"ai-memory\", resource_metadata=\"https://m.example/.well-known/oauth-protected-resource/mcp\", scope=\"mcp\"";

fn pepper() -> TokenPepper {
    TokenPepper::new("oauth-bearer-test-pepper")
}

struct Fixture {
    _tmp: TempDir,
    store: Store,
    /// Plain user `alice`: OAuth access token and an `aim_` key.
    alice_token: String,
    alice_key: String,
    /// Console operator (`role = root`) who signed in by password.
    root_user_token: String,
}

async fn issue_token(store: &Store, username: &str, resource: &str) -> String {
    let login = store
        .reader
        .find_login_user_by_username(username.into())
        .await
        .unwrap()
        .unwrap();
    let code = generate_oauth_secret(OAUTH_CODE_PREFIX).unwrap();
    let code_hash = hash_session_secret(&code);
    store
        .writer
        .insert_oauth_code(
            code_hash,
            NewAuthorizationCode {
                user_id: login.user.id,
                sign_in: OAuthSignIn::Password,
                proof: SignInProof::PasswordHash(login.password_hash.unwrap()),
                client_id: "https://client.example/meta.json".into(),
                client_name: None,
                redirect_uri: "https://client.example/cb".into(),
                code_challenge: CHALLENGE.into(),
                resource: resource.into(),
                scope: "mcp".into(),
            },
        )
        .await
        .unwrap();
    let access = generate_oauth_secret(OAUTH_ACCESS_TOKEN_PREFIX).unwrap();
    let refresh = generate_oauth_secret(OAUTH_REFRESH_TOKEN_PREFIX).unwrap();
    let outcome = store
        .writer
        .exchange_oauth_code(
            code_hash,
            CodeBinding {
                client_id: "https://client.example/meta.json".into(),
                redirect_uri: "https://client.example/cb".into(),
                resource: resource.into(),
            },
            VERIFIER.into(),
            NewTokenPair {
                access_hash: hash_session_secret(&access),
                refresh_hash: hash_session_secret(&refresh),
            },
        )
        .await
        .unwrap();
    assert!(matches!(outcome, ExchangeOutcome::Issued { .. }));
    access
}

pub(super) async fn create_user(store: &Store, username: &str, role: UserRole) {
    let phc = ai_memory_store::password::hash_password("password-for-test".into())
        .await
        .unwrap();
    store
        .writer
        .create_human_user(
            NewUser {
                username: username.into(),
                name: None,
                email: None,
            },
            role,
            Some(phc),
            false,
        )
        .await
        .unwrap();
}

async fn fixture() -> Fixture {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    create_user(&store, "alice", UserRole::User).await;
    create_user(&store, "operator", UserRole::Root).await;
    let alice = store
        .reader
        .find_user_by_username("alice".into())
        .await
        .unwrap()
        .unwrap();
    let alice_key = generate_api_key().unwrap();
    store
        .writer
        .create_api_credential(
            ApiCredentialId::new(),
            alice.id,
            "cli".into(),
            hash_token(&alice_key, &pepper()),
            None,
        )
        .await
        .unwrap();
    let alice_token = issue_token(&store, "alice", RESOURCE).await;
    let root_user_token = issue_token(&store, "operator", RESOURCE).await;
    Fixture {
        _tmp: tmp,
        store,
        alice_token,
        alice_key,
        root_user_token,
    }
}

fn base_auth(f: &Fixture) -> AuthState {
    AuthState::new(Some(ROOT.into()))
        .with_trusted_proxy_bearer(PROXY)
        .with_multiuser(pepper(), f.store.reader.clone(), f.store.writer.clone())
}

fn with_oauth(f: &Fixture, auth: AuthState, resource: &str) -> AuthState {
    auth.with_oauth(OAuthBearer {
        resource: resource.into(),
        resource_metadata_url: METADATA.into(),
        reader: f.store.reader.clone(),
        writer: f.store.writer.clone(),
    })
}

/// "<level>:<username>" so a test sees both who and at what level.
async fn who(
    Extension(level): Extension<AuthLevel>,
    Extension(actor): Extension<ActorContext>,
) -> String {
    let level = match level {
        AuthLevel::Anonymous => "anonymous",
        AuthLevel::Root => "root",
        AuthLevel::User => "user",
    };
    format!("{level}:{}", actor.user.unwrap_or_default())
}

/// The production mounting: `/mcp` behind `require_mcp_bearer`, the rest behind
/// `require_bearer`, merged, optionally nested under a base path.
fn app(f: &Fixture, auth: AuthState, nested: bool) -> Router {
    let auth = Arc::new(auth);
    let mcp = Router::new()
        .nest_service("/mcp", get(who))
        .layer(from_fn_with_state(auth.clone(), require_mcp_bearer));
    let rest = Router::new()
        .route("/hook", get(who))
        .route("/handoff", get(who))
        .route("/messages", get(who))
        .merge(identity::router(f.store.reader.clone(), false))
        .layer(from_fn_with_state(auth, require_bearer));
    let app = mcp.merge(rest);
    if nested {
        Router::new().nest("/memory", app)
    } else {
        app
    }
}

async fn call(app: &Router, nested: bool, path: &str, bearer: Option<&str>) -> Response {
    let uri = if nested {
        format!("/memory{path}")
    } else {
        path.to_owned()
    };
    let mut req = Request::builder().uri(uri);
    if let Some(bearer) = bearer {
        req = req.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    }
    app.clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn body(resp: Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn challenge(resp: &Response) -> String {
    resp.headers()
        .get(header::WWW_AUTHENTICATE)
        .expect("WWW-Authenticate")
        .to_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn an_access_token_authenticates_mcp_as_its_user_at_user_level() {
    let f = fixture().await;
    for nested in [false, true] {
        let app = app(&f, with_oauth(&f, base_auth(&f), RESOURCE), nested);
        let resp = call(&app, nested, "/mcp", Some(&f.alice_token)).await;
        assert_eq!(resp.status(), StatusCode::OK, "nested={nested}");
        assert_eq!(body(resp).await, "user:alice");
        // A `role = root` operator that signed in by password is still User:
        // the token carries per-project access, never root capability.
        let resp = call(&app, nested, "/mcp", Some(&f.root_user_token)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body(resp).await, "user:operator");
    }
}

#[tokio::test]
async fn an_access_token_is_refused_off_mcp() {
    let f = fixture().await;
    for nested in [false, true] {
        let app = app(&f, with_oauth(&f, base_auth(&f), RESOURCE), nested);
        for path in ["/hook", "/handoff", "/messages", "/identity"] {
            let resp = call(&app, nested, path, Some(&f.alice_token)).await;
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "{path} nested={nested}"
            );
            // Off `/mcp` the challenge never advertises OAuth.
            assert_eq!(challenge(&resp), PLAIN_CHALLENGE, "{path}");
        }
        // Control: the same user's `aim_` key is a legitimate machine bearer.
        let resp = call(&app, nested, "/identity", Some(&f.alice_key)).await;
        assert_eq!(resp.status(), StatusCode::OK, "nested={nested}");
    }
}

#[tokio::test]
async fn oauth_tokens_never_pass_require_bearer_or_dual_auth() {
    let f = fixture().await;
    let auth = Arc::new(with_oauth(&f, base_auth(&f), RESOURCE));
    for (name, router) in [
        (
            "require_bearer",
            Router::new()
                .route("/probe", get(who))
                .layer(from_fn_with_state(auth.clone(), require_bearer)),
        ),
        (
            "require_dual_auth",
            Router::new()
                .route("/probe", get(who))
                .layer(from_fn_with_state(auth.clone(), require_dual_auth)),
        ),
    ] {
        let resp = call(&router, false, "/probe", Some(&f.alice_token)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{name}");
        // Control: the `aim_` key passes the same layer.
        let resp = call(&router, false, "/probe", Some(&f.alice_key)).await;
        assert_eq!(resp.status(), StatusCode::OK, "{name} control");
    }
}

#[tokio::test]
async fn the_mcp_challenge_advertises_resource_metadata_only_with_oauth() {
    let f = fixture().await;
    for nested in [false, true] {
        let on = app(&f, with_oauth(&f, base_auth(&f), RESOURCE), nested);
        let resp = call(&on, nested, "/mcp", None).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(challenge(&resp), OAUTH_CHALLENGE);
        let resp = call(&on, nested, "/mcp", Some("not-a-token")).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            challenge(&resp),
            format!("{OAUTH_CHALLENGE}, error=\"invalid_token\"")
        );
        let resp = call(&on, nested, "/hook", None).await;
        assert_eq!(challenge(&resp), PLAIN_CHALLENGE);

        let off = app(&f, base_auth(&f), nested);
        let resp = call(&off, nested, "/mcp", None).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(challenge(&resp), PLAIN_CHALLENGE);
    }
}

#[tokio::test]
async fn without_oauth_an_access_token_is_rejected() {
    let f = fixture().await;
    for nested in [false, true] {
        let app = app(&f, base_auth(&f), nested);
        let resp = call(&app, nested, "/mcp", Some(&f.alice_token)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "nested={nested}");
        // Exactly today's challenge: without OAuth nothing advertises it.
        assert_eq!(challenge(&resp), PLAIN_CHALLENGE, "nested={nested}");
    }
    // Control: the same token works once OAuth is on.
    let on = app(&f, with_oauth(&f, base_auth(&f), RESOURCE), false);
    assert_eq!(
        call(&on, false, "/mcp", Some(&f.alice_token))
            .await
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn an_access_token_for_another_resource_is_refused() {
    let f = fixture().await;
    for nested in [false, true] {
        let app = app(
            &f,
            with_oauth(&f, base_auth(&f), "https://other.example/mcp"),
            nested,
        );
        let resp = call(&app, nested, "/mcp", Some(&f.alice_token)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "nested={nested}");
        // A refused `amo_` token was presented, so the OAuth challenge carries
        // `error="invalid_token"` (RFC 6750 section 3.1), exactly.
        assert_eq!(
            challenge(&resp),
            format!("{OAUTH_CHALLENGE}, error=\"invalid_token\""),
            "nested={nested}"
        );
        let unknown = format!("{OAUTH_ACCESS_TOKEN_PREFIX}{}", "A".repeat(43));
        let resp = call(&app, nested, "/mcp", Some(&unknown)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            challenge(&resp),
            format!("{OAUTH_CHALLENGE}, error=\"invalid_token\""),
            "unknown token, nested={nested}"
        );
    }
}

#[tokio::test]
async fn bearers_keep_working_with_oauth_on() {
    let f = fixture().await;
    for nested in [false, true] {
        let app = app(&f, with_oauth(&f, base_auth(&f), RESOURCE), nested);
        for path in ["/mcp", "/hook"] {
            let resp = call(&app, nested, path, Some(ROOT)).await;
            assert_eq!(resp.status(), StatusCode::OK, "root {path}");
            assert!(body(resp).await.starts_with("root:"));
            let resp = call(&app, nested, path, Some(&f.alice_key)).await;
            assert_eq!(resp.status(), StatusCode::OK, "aim_ {path}");
            assert_eq!(body(resp).await, "user:alice");
            let uri = if nested {
                format!("/memory{path}")
            } else {
                path.to_owned()
            };
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header(header::AUTHORIZATION, format!("Bearer {PROXY}"))
                        .header("x-memory-actor-user", "carol")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "proxy {path}");
            assert_eq!(body(resp).await, "user:carol");
        }
    }
}

/// The real MCP service behind `require_mcp_bearer`: per-project access has to
/// follow the OAuth user, exactly as it does for that user's `aim_` key.
#[tokio::test]
async fn project_access_follows_the_users_grants_through_an_access_token() {
    use ai_memory_core::{NewPage, PagePath, Tier};
    use ai_memory_mcp::AiMemoryServer;
    use ai_memory_store::{AccessMode, GrantLevel};
    use ai_memory_wiki::Wiki;
    use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService,
    };
    use serde_json::{Value, json};

    let f = fixture().await;
    let ws = f
        .store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let baked = f
        .store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let secret = f
        .store
        .writer
        .get_or_create_project(ws, "secret", None)
        .await
        .unwrap();
    f.store
        .writer
        .set_access_mode(secret, AccessMode::Restricted)
        .await
        .unwrap();
    f.store
        .writer
        .upsert_page(NewPage {
            workspace_id: ws,
            project_id: secret,
            path: PagePath::new("notes/private.md").unwrap(),
            title: "Private".into(),
            body: "restricted project evidence".into(),
            tier: Tier::Semantic,
            frontmatter_json: json!({}),
            pinned: false,
            links: vec![],
            author_id: None,
            expires_at: None,
            entities: vec![],
            evidence: vec![],
            trust_class: None,
        })
        .await
        .unwrap();
    let wiki = Wiki::new(f._tmp.path(), f.store.writer.clone())
        .unwrap()
        .with_store_reader(f.store.reader.clone());
    wiki.backfill_scope_manifests().await.unwrap();
    wiki.commit_all("fixture baseline").unwrap();
    let server = AiMemoryServer::new(f.store.reader.clone(), f.store.writer.clone(), ws, baked)
        .with_wiki(wiki);
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    let auth = Arc::new(with_oauth(&f, base_auth(&f), RESOURCE));
    let router = Router::new()
        .nest_service("/mcp", service)
        .layer(from_fn_with_state(auth, require_mcp_bearer));

    let read = |bearer: String| {
        let router = router.clone();
        async move {
            let request = Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {
                            "name": "memory_read_page",
                            "arguments": {
                                "workspace": "default",
                                "project": "secret",
                                "path": "notes/private.md"
                            }
                        }
                    })
                    .to_string(),
                ))
                .unwrap();
            let response = router.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 4_000_000)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            value.to_string()
        }
    };

    // No grant: the restricted project is refused to alice's token.
    let refused = read(f.alice_token.clone()).await;
    assert!(
        !refused.contains("restricted project evidence"),
        "an ungranted user read a restricted project: {refused}"
    );
    // Control: the same token reads it once alice holds a grant.
    let alice = f
        .store
        .reader
        .find_user_by_username("alice".into())
        .await
        .unwrap()
        .unwrap();
    f.store
        .writer
        .grant_memory(alice.id, secret, GrantLevel::Read, None)
        .await
        .unwrap();
    let admitted = read(f.alice_token.clone()).await;
    assert!(
        admitted.contains("restricted project evidence"),
        "a granted user was refused: {admitted}"
    );
}

/// Every extension a database-user rung puts on the request, as one string.
async fn identity(
    Extension(level): Extension<AuthLevel>,
    Extension(actor): Extension<ActorContext>,
    Extension(user_id): Extension<ai_memory_core::UserId>,
    Extension(viewer): Extension<ai_memory_core::AuthorizedViewer>,
) -> String {
    format!("{level:?}|{actor:?}|{user_id}|{viewer:?}")
}

/// Invariant #16 contract: an access token and an `aim_` key of the same user
/// put exactly the same identity on the request, so nothing past the auth
/// layer can treat the two doors differently.
#[tokio::test]
async fn an_access_token_and_a_key_of_one_user_carry_the_same_identity() {
    let f = fixture().await;
    let auth = Arc::new(with_oauth(&f, base_auth(&f), RESOURCE));
    let app = Router::new()
        .nest_service("/mcp", get(identity))
        .layer(from_fn_with_state(auth, require_mcp_bearer));
    let by_token = call(&app, false, "/mcp", Some(&f.alice_token)).await;
    assert_eq!(by_token.status(), StatusCode::OK);
    let by_key = call(&app, false, "/mcp", Some(&f.alice_key)).await;
    assert_eq!(by_key.status(), StatusCode::OK);
    let (by_token, by_key) = (body(by_token).await, body(by_key).await);
    assert!(by_token.starts_with("User|"), "{by_token}");
    assert!(by_token.contains("\"alice\""), "{by_token}");
    assert_eq!(by_token, by_key);
}

/// Two users, each connected through OAuth, in front of the real MCP service
/// with a per-actor active-project pointer.
struct TwoUsers {
    f: Fixture,
    router: Router,
    active: ai_memory_core::ActiveProject,
    ws: ai_memory_core::WorkspaceId,
    bob_token: String,
}

async fn two_users() -> TwoUsers {
    use ai_memory_core::{ActiveProject, ActiveProjectMode};
    use ai_memory_mcp::AiMemoryServer;
    use ai_memory_wiki::Wiki;
    use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService,
    };

    let f = fixture().await;
    create_user(&f.store, "bob", UserRole::User).await;
    let bob_token = issue_token(&f.store, "bob", RESOURCE).await;
    let ws = f
        .store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let baked = f
        .store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let wiki = Wiki::new(f._tmp.path(), f.store.writer.clone()).unwrap();
    let active = ActiveProject::with_config(
        ActiveProjectMode::PerActor,
        std::time::Duration::from_secs(60),
        ai_memory_core::DEFAULT_MAX_ENTRIES,
    );
    let server = AiMemoryServer::new(f.store.reader.clone(), f.store.writer.clone(), ws, baked)
        .with_wiki(wiki)
        .with_active_project(active.clone());
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    let auth = Arc::new(with_oauth(&f, base_auth(&f), RESOURCE));
    let router = Router::new()
        .nest_service("/mcp", service)
        .layer(from_fn_with_state(auth, require_mcp_bearer));
    TwoUsers {
        f,
        router,
        active,
        ws,
        bob_token,
    }
}

/// One MCP tool call with `bearer`; the tool's text output.
async fn tool(router: &Router, bearer: &str, name: &str, arguments: serde_json::Value) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .body(Body::from(
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": name, "arguments": arguments},
            })
            .to_string(),
        ))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value: serde_json::Value = serde_json::from_str(&body(response).await).unwrap();
    assert!(value.get("error").is_none(), "{value}");
    value
        .pointer("/result/content")
        .and_then(|c| c.as_array())
        .unwrap_or_else(|| panic!("no result.content: {value}"))
        .iter()
        .filter_map(|item| item["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Invariant #16 through the OAuth door: a handoff one member begins with an
/// access token is theirs. Another member's token cannot claim it; the
/// owner's can.
#[tokio::test]
async fn a_handoff_begun_with_an_access_token_is_claimed_only_by_its_owner() {
    let h = two_users().await;
    let scope = serde_json::json!({"workspace": "default", "project": "scratch"});
    let mut begin = scope.clone();
    begin["summary"] = "alices-baton".into();
    let begun = tool(&h.router, &h.f.alice_token, "memory_handoff_begin", begin).await;
    assert!(begun.contains("handoff_id"), "{begun}");

    let stolen = tool(
        &h.router,
        &h.bob_token,
        "memory_handoff_accept",
        scope.clone(),
    )
    .await;
    assert!(
        !stolen.contains("alices-baton"),
        "bob's token claimed alice's baton: {stolen}"
    );
    let claimed = tool(&h.router, &h.f.alice_token, "memory_handoff_accept", scope).await;
    assert!(
        claimed.contains("alices-baton"),
        "the owner's token could not claim the baton: {claimed}"
    );
}

/// Invariant #16 through the OAuth door: the active-project pointer is keyed
/// by the caller, so two members' tokens each resolve their own current
/// project and never the one the other published last.
#[tokio::test]
async fn two_access_tokens_keep_their_own_active_project() {
    use ai_memory_core::{ActorKey, NewPage, PagePath, Tier};

    let h = two_users().await;
    for (username, project, marker) in [
        ("alice", "alice-proj", "alicemarker"),
        ("bob", "bob-proj", "bobmarker"),
    ] {
        let proj =
            h.f.store
                .writer
                .get_or_create_project(h.ws, project, None)
                .await
                .unwrap();
        h.f.store
            .writer
            .upsert_page(NewPage {
                workspace_id: h.ws,
                project_id: proj,
                path: PagePath::new("notes/pointer.md").unwrap(),
                title: format!("Pointer probe for {username}"),
                body: format!("pointerprobe {marker}"),
                tier: Tier::Semantic,
                frontmatter_json: serde_json::json!({}),
                pinned: false,
                links: vec![],
                author_id: None,
                expires_at: None,
                entities: vec![],
                evidence: vec![],
                trust_class: None,
            })
            .await
            .unwrap();
        // What the hook router publishes when this member's harness starts a
        // session in the project (its `aim_` key names the same user).
        let key = ActorContext {
            user: Some(username.into()),
            ..ActorContext::default()
        }
        .identity_key()
        .map(|key| key.storage_key());
        h.active.set_for(
            &ActorKey {
                user: key,
                session_id: None,
            },
            h.ws,
            proj,
            false,
        );
    }

    let query = serde_json::json!({"query": "pointerprobe", "limit": 10});
    for (token, own, other) in [
        (&h.f.alice_token, "alicemarker", "bobmarker"),
        (&h.bob_token, "bobmarker", "alicemarker"),
    ] {
        let text = tool(&h.router, token, "memory_query", query.clone()).await;
        assert!(text.contains(own), "missing {own}: {text}");
        assert!(!text.contains(other), "leaked {other}: {text}");
    }
}
