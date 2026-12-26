//! The in-process authorization engine: request validation and the password
//! or `aim_` key decision (#2950). The routes are driven directly with a
//! `ConnectInfo` extension, the way the web page's calls reach them.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ai_memory_core::{ApiCredentialId, AuthLevel, NewUser, UserRole};
use ai_memory_mcp::auth::{AuthState, require_mcp_bearer};
use ai_memory_mcp::oauth::{
    ClientOrigin, Issuer, OAuthSettings, OAuthState, SignInMethods, engine_router, token_router,
};
use ai_memory_mcp::require_dual_auth;
use ai_memory_store::{Store, TokenPepper, generate_api_key, hash_token};
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Extension};
use axum::http::{Request, StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

use super::oauth_bearer::{CHALLENGE, VERIFIER, create_user};

const ISSUER: &str = "https://m.example";
const PASSWORD: &str = "password-for-test";
const ROOT_BEARER: &str = "root-bearer-for-authorize-tests";
const PROXY_BEARER: &str = "proxy-bearer-for-authorize-tests";
/// Paths of the client's own redirect URIs, on the document's origin (a
/// client may only return to its own origin or to loopback).
const REDIRECT_PATH: &str = "/api/mcp/auth_callback";
const REDIRECT_WITH_QUERY_PATH: &str = "/q?tenant=a";
const LOOPBACK_REDIRECT: &str = "http://localhost/callback";
const CHECK: &str = "/oauth/v1/authorize/check";
const DECISION: &str = "/oauth/v1/authorize/decision";

/// Serves the client metadata document on a loopback port: redirect URIs on
/// the document's own origin (plain `http`, since the test server has no TLS,
/// so they pass as loopback; the `https` same-origin rule is proven by the
/// unit tests in `oauth::config`), plus a loopback one like Claude Code's.
async fn serve_document() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let doc = json!({
        "client_id": format!("{origin}/c.json"),
        "client_name": "Test Client",
        "redirect_uris": [
            format!("{origin}{REDIRECT_PATH}"),
            format!("{origin}{REDIRECT_WITH_QUERY_PATH}"),
            LOOPBACK_REDIRECT,
        ],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    })
    .to_string();
    let app = Router::new().route(
        "/c.json",
        get(move || {
            let doc = doc.clone();
            async move { ([(header::CONTENT_TYPE, "application/json")], doc).into_response() }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    origin
}

struct Fixture {
    _tmp: TempDir,
    store: Store,
    state: OAuthState,
    origin: String,
    client_id: String,
    /// The document's own redirect URI.
    redirect: String,
    alice_key: String,
    revoked_key: String,
}

fn pepper() -> TokenPepper {
    TokenPepper::new("oauth-authorize-test-pepper")
}

async fn fixture_with(methods: SignInMethods) -> Fixture {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    create_user(&store, "alice", UserRole::User).await;
    create_user(&store, "operator", UserRole::Root).await;
    // A disabled user and one with no password: both look like "no such user".
    create_user(&store, "dora", UserRole::User).await;
    let dora = store
        .reader
        .find_user_by_username("dora".into())
        .await
        .unwrap()
        .unwrap();
    store.writer.set_user_disabled(dora.id, true).await.unwrap();
    store
        .writer
        .create_human_user(
            NewUser {
                username: "nopw".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    let phc = ai_memory_store::password::hash_password(PASSWORD.into())
        .await
        .unwrap();
    store
        .writer
        .create_human_user(
            NewUser {
                username: "mia".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            Some(phc),
            true,
        )
        .await
        .unwrap();
    let alice = store
        .reader
        .find_user_by_username("alice".into())
        .await
        .unwrap()
        .unwrap();
    let mut keys = Vec::new();
    for label in ["live", "revoked"] {
        let key = generate_api_key().unwrap();
        let id = ApiCredentialId::new();
        store
            .writer
            .create_api_credential(
                id,
                alice.id,
                label.into(),
                hash_token(&key, &pepper()),
                None,
            )
            .await
            .unwrap();
        keys.push((key, id));
    }
    store.writer.revoke_api_credential(keys[1].1).await.unwrap();

    let origin = serve_document().await;
    let client_id = format!("{origin}/c.json");
    let state = OAuthState::new(
        OAuthSettings {
            issuer: Issuer::parse(ISSUER).unwrap(),
            client_origins: vec![ClientOrigin::parse(&origin).unwrap()],
        },
        store.reader.clone(),
        store.writer.clone(),
        Some(pepper()),
        None,
        methods,
    );
    Fixture {
        _tmp: tmp,
        store,
        state,
        redirect: format!("{origin}{REDIRECT_PATH}"),
        origin,
        client_id,
        alice_key: keys[0].0.clone(),
        revoked_key: keys[1].0.clone(),
    }
}

async fn fixture() -> Fixture {
    fixture_with(SignInMethods {
        password: true,
        api_key: true,
    })
    .await
}

impl Fixture {
    fn engine(&self) -> Router {
        engine_router(self.state.clone())
    }

    /// A valid request body, with `extra` merged over it (`null` removes).
    fn params(&self, extra: Value) -> Value {
        let mut base = json!({
            "response_type": "code",
            "client_id": self.client_id,
            "redirect_uri": self.redirect,
            "code_challenge": CHALLENGE,
            "code_challenge_method": "S256",
            "state": "st-1",
        });
        for (k, v) in extra.as_object().unwrap() {
            if v.is_null() {
                base.as_object_mut().unwrap().remove(k);
            } else {
                base[k] = v.clone();
            }
        }
        base
    }
}

async fn post_as(
    app: &Router,
    path: &str,
    content_type: &str,
    body: String,
) -> (StatusCode, Value) {
    post_from(app, path, content_type, body, "203.0.113.9:4444").await
}

async fn post_from(
    app: &Router,
    path: &str,
    content_type: &str,
    body: String,
    peer: &str,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn post(app: &Router, path: &str, body: &Value) -> (StatusCode, Value) {
    post_as(app, path, "application/json", body.to_string()).await
}

/// The base and query parameters of a redirect.
fn query_of(redirect: &str) -> (String, HashMap<String, String>) {
    let (base, query) = redirect.split_once('?').expect("redirect has a query");
    (
        base.to_owned(),
        serde_urlencoded::from_str(query).expect("query parses"),
    )
}

fn password_decision(f: &Fixture, user: &str, password: &str) -> Value {
    f.params(json!({"method": "password", "username": user, "password": password}))
}

fn key_decision(f: &Fixture, key: &str) -> Value {
    f.params(json!({"method": "api_key", "api_key": key}))
}

fn code_of(body: &Value) -> String {
    let (_, q) = query_of(body["redirect"].as_str().expect("a redirect"));
    q["code"].clone()
}

async fn exchange(app: &Router, f: &Fixture, code: &str) -> (StatusCode, Value) {
    let form = serde_urlencoded::to_string([
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", f.redirect.as_str()),
        ("client_id", f.client_id.as_str()),
        ("code_verifier", VERIFIER),
    ])
    .unwrap();
    post_as(
        app,
        "/oauth/token",
        "application/x-www-form-urlencoded",
        form,
    )
    .await
}

#[tokio::test]
async fn check_refuses_unknown_clients_and_bad_redirects_without_redirecting() {
    let f = fixture().await;
    let app = f.engine();
    let cases = [
        // Not under an allowed origin.
        (
            json!({"client_id": "https://evil.example/c.json"}),
            "invalid_client",
        ),
        // Allowed origin, but no such document.
        (
            json!({"client_id": format!("{}/missing.json", f.origin)}),
            "invalid_client",
        ),
        (json!({"client_id": null}), "invalid_client"),
        // A return the document does not list.
        (
            json!({"redirect_uri": "https://evil.example/cb"}),
            "invalid_redirect_uri",
        ),
        (
            json!({"redirect_uri": format!("{}/", f.redirect)}),
            "invalid_redirect_uri",
        ),
        (json!({"redirect_uri": null}), "invalid_redirect_uri"),
        // The loopback exception is for loopback hosts only.
        (
            json!({"redirect_uri": "http://client.example/callback"}),
            "invalid_redirect_uri",
        ),
    ];
    for (extra, error) in cases {
        let (status, body) = post(&app, CHECK, &f.params(extra.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{extra}");
        assert_eq!(body["error"], error, "{extra}");
        assert!(body.get("redirect").is_none(), "{extra}: must not redirect");
    }
    // Control: the unmodified request is accepted.
    let (status, _) = post(&app, CHECK, &f.params(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    // The decision route applies the same gate before looking at credentials.
    let body = f.params(
        json!({"redirect_uri": "https://evil.example/cb", "method": "password", "username": "alice", "password": PASSWORD}),
    );
    let (status, body) = post(&app, DECISION, &body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_redirect_uri");
}

#[tokio::test]
async fn check_redirects_protocol_errors_back_with_state_and_iss() {
    let f = fixture().await;
    let app = f.engine();
    let long_challenge = format!("{CHALLENGE}AAAAAAAAA");
    let cases = [
        (
            json!({"response_type": "token"}),
            "unsupported_response_type",
        ),
        (json!({"code_challenge": null}), "invalid_request"),
        (json!({"code_challenge_method": "plain"}), "invalid_request"),
        (json!({"code_challenge_method": null}), "invalid_request"),
        (
            json!({"code_challenge": &CHALLENGE[..42]}),
            "invalid_request",
        ),
        (json!({"code_challenge": long_challenge}), "invalid_request"),
        (
            json!({"code_challenge": format!("{}+", &CHALLENGE[..42])}),
            "invalid_request",
        ),
        (json!({"scope": "admin"}), "invalid_scope"),
        (json!({"scope": "mcp admin"}), "invalid_scope"),
        (json!({"resource": "https://outro/mcp"}), "invalid_target"),
    ];
    for (extra, error) in cases {
        for path in [CHECK, DECISION] {
            let mut body = f.params(extra.clone());
            body["method"] = json!("password");
            body["username"] = json!("alice");
            body["password"] = json!(PASSWORD);
            let (status, resp) = post(&app, path, &body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{extra} {path}");
            let (base, q) = query_of(resp["redirect"].as_str().expect("redirect"));
            assert_eq!(base, f.redirect, "{extra}");
            assert_eq!(q["error"], error, "{extra} {path}");
            assert_eq!(q["state"], "st-1", "{extra}");
            assert_eq!(q["iss"], ISSUER, "{extra}");
            assert!(!q.contains_key("code"), "{extra}");
        }
    }
    // Controls: the explicit defaults are accepted, and a missing state is
    // simply not echoed.
    let ok = f.params(json!({"scope": "mcp", "resource": format!("{ISSUER}/mcp")}));
    assert_eq!(post(&app, CHECK, &ok).await.0, StatusCode::OK);
    let (_, resp) = post(
        &app,
        CHECK,
        &f.params(json!({"state": null, "response_type": "x"})),
    )
    .await;
    let (_, q) = query_of(resp["redirect"].as_str().unwrap());
    assert!(!q.contains_key("state"));
    // A redirect URI that already has a query gets `&`, not a second `?`.
    let (_, resp) = post(
        &app,
        CHECK,
        &f.params(json!({
            "redirect_uri": format!("{}{REDIRECT_WITH_QUERY_PATH}", f.origin),
            "response_type": "x",
        })),
    )
    .await;
    let url = resp["redirect"].as_str().unwrap();
    assert_eq!(url.matches('?').count(), 1, "{url}");
    assert!(
        url.starts_with(&format!("{}/q?tenant=a&error=", f.origin)),
        "{url}"
    );
}

/// MCP 2026-07-28: servers SHOULD accept uppercase scheme and host in
/// `resource`. The path still has to match, and another host never does.
#[tokio::test]
async fn the_resource_accepts_uppercase_scheme_and_host_only() {
    let f = fixture().await;
    let app = f.engine();
    for resource in ["HTTPS://M.EXAMPLE/mcp", "https://M.example:443/mcp"] {
        let (status, body) = post(&app, CHECK, &f.params(json!({"resource": resource}))).await;
        assert_eq!(status, StatusCode::OK, "{resource}: {body}");
        let (status, body) = post(
            &app,
            DECISION,
            &f.params(json!({
                "resource": resource,
                "method": "password",
                "username": "alice",
                "password": PASSWORD,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{resource}: {body}");
        // The code is bound to the configured resource, so the exchange that
        // names it the canonical way succeeds.
        let (status, tok) = exchange(&token_router(f.state.clone()), &f, &code_of(&body)).await;
        assert_eq!(status, StatusCode::OK, "{resource}: {tok}");
    }
    for resource in ["HTTPS://OTHER.EXAMPLE/mcp", "https://m.example/MCP"] {
        let (status, body) = post(&app, CHECK, &f.params(json!({"resource": resource}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{resource}");
        let (_, q) = query_of(body["redirect"].as_str().expect("redirect"));
        assert_eq!(q["error"], "invalid_target", "{resource}");
    }
}

#[tokio::test]
async fn check_describes_a_valid_request() {
    let f = fixture().await;
    let app = f.engine();
    let (status, body) = post(&app, CHECK, &f.params(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["client_host"], "127.0.0.1");
    assert_eq!(body["client_name"], "Test Client");
    // The test client lives on a loopback origin, so its own return is
    // loopback too and is flagged as such.
    assert_eq!(body["redirect_host"], "127.0.0.1");
    assert_eq!(body["loopback"], true);
    assert_eq!(body["methods"], json!({"password": true, "api_key": true}));
    let (base, q) = query_of(body["cancel"].as_str().unwrap());
    assert_eq!(base, f.redirect);
    assert_eq!(q["error"], "access_denied");
    assert_eq!(q["state"], "st-1");
    assert_eq!(q["iss"], ISSUER);

    // A loopback return is flagged, and any port matches the registered one.
    let (status, body) = post(
        &app,
        CHECK,
        &f.params(json!({"redirect_uri": "http://localhost:51234/callback"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["redirect_host"], "localhost");
    assert_eq!(body["loopback"], true);

    // The methods mirror the configuration.
    let g = fixture_with(SignInMethods {
        password: false,
        api_key: true,
    })
    .await;
    let (_, body) = post(&g.engine(), CHECK, &g.params(json!({}))).await;
    assert_eq!(body["methods"], json!({"password": false, "api_key": true}));
}

#[tokio::test]
async fn password_sign_in_issues_a_code() {
    let f = fixture().await;
    let app = f.engine();
    // The username is trimmed, as `/auth/login` does.
    let (status, body) = post(&app, DECISION, &password_decision(&f, "  alice ", PASSWORD)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (base, q) = query_of(body["redirect"].as_str().unwrap());
    assert_eq!(base, f.redirect);
    assert!(q["code"].starts_with("amc_"), "{q:?}");
    assert_eq!(q["state"], "st-1");
    assert_eq!(q["iss"], ISSUER);

    let tokens = token_router(f.state.clone());
    let (status, tok) = exchange(&tokens, &f, &q["code"]).await;
    assert_eq!(status, StatusCode::OK, "{tok}");
    assert!(tok["access_token"].as_str().unwrap().starts_with("amo_"));
    // The code is single use.
    let (status, _) = exchange(&tokens, &f, &q["code"]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn password_failures_look_alike_and_count_toward_the_limiter() {
    let f = fixture().await;
    let app = f.engine();
    let mut attempts = vec![
        password_decision(&f, "alice", "wrong-password"),
        password_decision(&f, "nobody", PASSWORD),
        password_decision(&f, "dora", PASSWORD),
        password_decision(&f, "nopw", PASSWORD),
    ];
    // Key failures spend the same budget: a guesser cannot switch methods to
    // get a second one.
    attempts.push(key_decision(&f, "not-a-key"));
    attempts.push(key_decision(&f, ROOT_BEARER));
    attempts.push(key_decision(&f, &f.revoked_key));
    attempts.push(key_decision(
        &f,
        "aim_0000000000000000000000000000000000000000000",
    ));
    attempts.push(key_decision(&f, ""));
    attempts.push(password_decision(&f, "alice", "wrong-again"));
    assert_eq!(attempts.len(), 10);
    let mut bodies = Vec::new();
    for a in &attempts {
        let (status, body) = post(&app, DECISION, a).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{a}");
        bodies.push(body);
    }
    assert!(
        bodies
            .iter()
            .all(|b| *b == json!({"error": "invalid_credentials"})),
        "{bodies:?}"
    );
    // The 11th attempt from the same IP is refused, even with the right
    // credentials: the window is spent.
    let (status, body) = post(&app, DECISION, &password_decision(&f, "alice", PASSWORD)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body, json!({"error": "too_many_attempts"}));
    let (status, _) = post(&app, DECISION, &key_decision(&f, &f.alice_key)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    // The limiter runs first, before the client is resolved: a spent window
    // refuses even a request whose client would be refused anyway, so a
    // blocked guesser cannot make the server fetch anything either.
    let missing = f.params(json!({
        "client_id": format!("{}/missing.json", f.origin),
        "method": "password",
        "username": "alice",
        "password": PASSWORD,
    }));
    let (status, body) = post(&app, DECISION, &missing).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");

    // Control: a fresh budget signs in with the same credentials.
    let g = fixture().await;
    let (status, _) = post(
        &g.engine(),
        DECISION,
        &password_decision(&g, "alice", PASSWORD),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

/// One failed decision from its own peer, timed. Each run uses a fresh
/// peer, so no run spends the limiter's budget of another.
async fn timed_refusal(app: &Router, body: &Value, peer: u32) -> Duration {
    let peer = format!("198.51.100.{}:4444", peer);
    let start = Instant::now();
    let (status, _) = post_from(app, DECISION, "application/json", body.to_string(), &peer).await;
    let elapsed = start.elapsed();
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    elapsed
}

/// An unknown user pays a dummy KDF run, so "no such user" costs what a
/// wrong password costs and the page cannot be used to enumerate accounts by
/// timing. Without the dummy run an unknown user answers in microseconds
/// against an Argon2 verification of tens of milliseconds. The two kinds of
/// run alternate, so a burst of load from other tests in the same process
/// hits both alike, and each run comes from its own peer, so the limiter's
/// budget is never the thing under test. The bound (a quarter, on the
/// fastest of four runs each, after one warm-up each) leaves wide room.
#[tokio::test]
async fn an_unknown_user_costs_a_kdf_run_like_a_wrong_password() {
    let f = fixture().await;
    let app = f.engine();
    let wrong = password_decision(&f, "alice", "wrong-password");
    let unknown = password_decision(&f, "nobody", PASSWORD);
    let _ = timed_refusal(&app, &wrong, 1).await;
    let _ = timed_refusal(&app, &unknown, 2).await;
    let (mut best_wrong, mut best_unknown) = (Duration::MAX, Duration::MAX);
    for round in 0..4 {
        best_wrong = best_wrong.min(timed_refusal(&app, &wrong, 10 + 2 * round).await);
        best_unknown = best_unknown.min(timed_refusal(&app, &unknown, 11 + 2 * round).await);
    }
    assert!(
        best_unknown * 4 >= best_wrong,
        "unknown user {best_unknown:?} vs wrong password {best_wrong:?}: no KDF ran"
    );
}

#[tokio::test]
async fn must_change_password_is_refused() {
    let f = fixture().await;
    let app = f.engine();
    let (status, body) = post(&app, DECISION, &password_decision(&f, "mia", PASSWORD)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({"error": "password_change_required"}));
    // A wrong password for the same user is still a plain failure: the
    // refusal does not confirm the account state to a guesser.
    let (status, body) = post(&app, DECISION, &password_decision(&f, "mia", "wrong")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, json!({"error": "invalid_credentials"}));
}

#[tokio::test]
async fn key_sign_in_accepts_only_user_keys() {
    let f = fixture().await;
    // Surrounding whitespace from a paste is trimmed.
    let padded = format!("  \n{}\n ", f.alice_key);
    let (status, body) = post(&f.engine(), DECISION, &key_decision(&f, &padded)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, q) = query_of(body["redirect"].as_str().unwrap());
    assert!(q["code"].starts_with("amc_"));
    assert_eq!(q["iss"], ISSUER);

    // The root and proxy bearers are real machine credentials on `/mcp`; the
    // engine must not turn them into a user's grant. One fixture per bad
    // value keeps each attempt on a fresh limiter budget.
    for bad in [
        ROOT_BEARER,
        PROXY_BEARER,
        f.revoked_key.as_str(),
        "just some text",
        "",
    ] {
        let g = fixture().await;
        let (status, body) = post(&g.engine(), DECISION, &key_decision(&g, bad)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{bad:?}");
        assert_eq!(body, json!({"error": "invalid_credentials"}), "{bad:?}");
    }
}

/// Who the stub `/mcp` sees.
async fn level(Extension(level): Extension<AuthLevel>) -> &'static str {
    match level {
        AuthLevel::Anonymous => "anonymous",
        AuthLevel::Root => "root",
        AuthLevel::User => "user",
    }
}

async fn call(app: &Router, path: &str, bearer: &str) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn a_root_password_sign_in_yields_a_user_level_token() {
    let f = fixture().await;
    let (status, body) = post(
        &f.engine(),
        DECISION,
        &password_decision(&f, "operator", PASSWORD),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let code = code_of(&body);
    let (status, tok) = exchange(&token_router(f.state.clone()), &f, &code).await;
    assert_eq!(status, StatusCode::OK, "{tok}");
    let access = tok["access_token"].as_str().unwrap();

    let auth = Arc::new(
        AuthState::new(Some(ROOT_BEARER.into()))
            .with_multiuser(pepper(), f.store.reader.clone(), f.store.writer.clone())
            .with_oauth(f.state.bearer()),
    );
    let mcp = Router::new()
        .route("/mcp", get(level))
        .layer(from_fn_with_state(auth.clone(), require_mcp_bearer));
    let resp = call(&mcp, "/mcp", access).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    assert_eq!(&bytes[..], b"user", "a root operator's token is user level");
    // Control: the root bearer is root on the same stub.
    let resp = call(&mcp, "/mcp", ROOT_BEARER).await;
    let bytes = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    assert_eq!(&bytes[..], b"root");

    // The same token is no credential for a route behind `require_dual_auth`.
    let dual = Router::new()
        .route("/admin", get(level))
        .layer(from_fn_with_state(auth, require_dual_auth));
    let resp = call(&dual, "/admin", access).await;
    assert!(
        matches!(
            resp.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ),
        "{}",
        resp.status()
    );
}

#[tokio::test]
async fn decision_requires_a_json_body() {
    let f = fixture().await;
    let app = f.engine();
    let form = serde_urlencoded::to_string([
        ("method", "password"),
        ("username", "alice"),
        ("password", PASSWORD),
    ])
    .unwrap();
    for path in [CHECK, DECISION] {
        let (status, _) = post_as(
            &app,
            path,
            "application/x-www-form-urlencoded",
            form.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{path}");
        let (status, _) = post_as(&app, path, "text/plain", "{}".into()).await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{path}");
    }
    // Control: the same credentials as JSON sign in.
    let (status, _) = post(&app, DECISION, &password_decision(&f, "alice", PASSWORD)).await;
    assert_eq!(status, StatusCode::OK);
    // The body cap is 64 KiB.
    let huge = json!({"client_id": "x".repeat(70 * 1024)});
    let (status, _) = post(&app, CHECK, &huge).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn methods_not_configured_are_refused() {
    let f = fixture_with(SignInMethods {
        password: false,
        api_key: true,
    })
    .await;
    let app = f.engine();
    let (status, body) = post(&app, DECISION, &password_decision(&f, "alice", PASSWORD)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "method_unavailable"}));
    let (status, body) = post(&app, DECISION, &f.params(json!({"method": "sso"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "method_unavailable"}));
    // Control: the configured method signs in.
    let (status, _) = post(&app, DECISION, &key_decision(&f, &f.alice_key)).await;
    assert_eq!(status, StatusCode::OK);

    let g = fixture_with(SignInMethods {
        password: true,
        api_key: false,
    })
    .await;
    let (status, body) = post(&g.engine(), DECISION, &key_decision(&g, &g.alice_key)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "method_unavailable"}));
}

/// Gives `f.client_id` a live grant for alice straight through the store, so
/// the engine never fetched (or cached) its document.
async fn connect_without_fetching(f: &Fixture) {
    let credential = f
        .store
        .reader
        .list_api_credentials()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.label == "live")
        .unwrap();
    let code = ai_memory_store::hash_session_secret(
        &ai_memory_store::generate_oauth_secret(ai_memory_core::OAUTH_CODE_PREFIX).unwrap(),
    );
    let resource = format!("{ISSUER}/mcp");
    f.store
        .writer
        .insert_oauth_code(
            code,
            ai_memory_store::NewAuthorizationCode {
                user_id: credential.user_id,
                sign_in: ai_memory_store::OAuthSignIn::ApiKey(credential.id),
                proof: ai_memory_store::SignInProof::ApiKeyHash(hash_token(
                    &f.alice_key,
                    &pepper(),
                )),
                client_id: f.client_id.clone(),
                client_name: None,
                redirect_uri: f.redirect.clone(),
                code_challenge: CHALLENGE.into(),
                resource: resource.clone(),
                scope: "mcp".into(),
            },
        )
        .await
        .unwrap();
    let secret = |prefix| {
        ai_memory_store::hash_session_secret(
            &ai_memory_store::generate_oauth_secret(prefix).unwrap(),
        )
    };
    let outcome = f
        .store
        .writer
        .exchange_oauth_code(
            code,
            ai_memory_store::CodeBinding {
                client_id: f.client_id.clone(),
                redirect_uri: f.redirect.clone(),
                resource,
            },
            VERIFIER.into(),
            ai_memory_store::NewTokenPair {
                access_hash: secret(ai_memory_core::OAUTH_ACCESS_TOKEN_PREFIX),
                refresh_hash: secret(ai_memory_core::OAUTH_REFRESH_TOKEN_PREFIX),
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        ai_memory_store::ExchangeOutcome::Issued { .. }
    ));
}

/// Strangers with several addresses can spend an origin's whole fetch
/// ceiling for the minute. A `client_id` that backs a live grant is still
/// fetched past it, so connected clients can sign in again; one without a
/// live grant is refused.
#[tokio::test]
async fn a_client_with_a_live_grant_refetches_past_a_spent_origin_ceiling() {
    let f = fixture().await;
    let app = f.engine();
    for i in 0..120u16 {
        let body = f.params(json!({"client_id": format!("{}/x{i}.json", f.origin)}));
        let peer = format!("198.51.100.{}:4000", i / 30);
        let (status, reply) =
            post_from(&app, CHECK, "application/json", body.to_string(), &peer).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(reply["error"], "invalid_client");
    }
    let fresh = "198.51.100.200:4000";

    // Control: no live grant yet, so the never-fetched client is refused.
    let (status, reply) = post_from(
        &app,
        CHECK,
        "application/json",
        f.params(json!({})).to_string(),
        fresh,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(reply["error"], "invalid_client");

    connect_without_fetching(&f).await;
    let (status, reply) = post_from(
        &app,
        CHECK,
        "application/json",
        f.params(json!({})).to_string(),
        fresh,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
}
