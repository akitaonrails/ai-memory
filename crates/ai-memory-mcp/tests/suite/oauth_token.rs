//! OAuth metadata documents and the token endpoint (#2950).

use std::sync::Arc;

use ai_memory_core::{OAUTH_CODE_PREFIX, UserRole};
use ai_memory_mcp::auth::{AuthState, require_mcp_bearer};
use ai_memory_mcp::oauth::{
    Issuer, OAuthSettings, OAuthState, SignInMethods, token_router, well_known_router,
};
use ai_memory_store::{
    NewAuthorizationCode, OAuthSignIn, SignInProof, Store, TokenPepper, generate_oauth_secret,
    hash_session_secret,
};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::response::Response;
use axum::routing::get;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

use super::oauth_bearer::{CHALLENGE, VERIFIER, create_user};

const ISSUER: &str = "https://m.example";
const CLIENT: &str = "https://client.example/meta.json";
const REDIRECT: &str = "https://client.example/cb";
/// Well-formed (43 unreserved characters) but not the preimage of the challenge.
const BAD_VERIFIER: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const ROOT: &str = "root-bearer-for-oauth-token-tests";

struct Fixture {
    _tmp: TempDir,
    store: Store,
    state: OAuthState,
}

fn state(store: &Store, issuer: &str) -> OAuthState {
    OAuthState::new(
        OAuthSettings {
            issuer: Issuer::parse(issuer).unwrap(),
            client_origins: Vec::new(),
        },
        store.reader.clone(),
        store.writer.clone(),
        None,
        None,
        SignInMethods {
            password: true,
            api_key: false,
        },
    )
}

async fn fixture() -> Fixture {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    create_user(&store, "alice", UserRole::User).await;
    let state = state(&store, ISSUER);
    Fixture {
        _tmp: tmp,
        store,
        state,
    }
}

/// A code as the authorization step would have issued it, for the resource.
async fn issue_code(f: &Fixture) -> String {
    let login = f
        .store
        .reader
        .find_login_user_by_username("alice".into())
        .await
        .unwrap()
        .unwrap();
    let code = generate_oauth_secret(OAUTH_CODE_PREFIX).unwrap();
    f.store
        .writer
        .insert_oauth_code(
            hash_session_secret(&code),
            NewAuthorizationCode {
                user_id: login.user.id,
                sign_in: OAuthSignIn::Password,
                proof: SignInProof::PasswordHash(login.password_hash.unwrap()),
                client_id: CLIENT.into(),
                client_name: None,
                redirect_uri: REDIRECT.into(),
                code_challenge: CHALLENGE.into(),
                resource: format!("{ISSUER}/mcp"),
                scope: "mcp".into(),
            },
        )
        .await
        .unwrap();
    code
}

fn encode(raw: &str) -> String {
    raw.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

async fn post_token(app: &Router, form: &[(&str, &str)]) -> Response {
    let body = form
        .iter()
        .map(|(k, v)| format!("{k}={}", encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/oauth/token")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn json_body(resp: Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn code_form(code: &str) -> Vec<(&str, &str)> {
    vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", REDIRECT),
        ("client_id", CLIENT),
        ("code_verifier", VERIFIER),
    ]
}

/// Exchanges a fresh code and returns `(access, refresh)`.
async fn exchange(f: &Fixture, app: &Router) -> (String, String) {
    let code = issue_code(f).await;
    let resp = post_token(app, &code_form(&code)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = json_body(resp).await;
    (
        v["access_token"].as_str().unwrap().to_owned(),
        v["refresh_token"].as_str().unwrap().to_owned(),
    )
}

async fn refresh(app: &Router, token: &str, client: &str) -> Response {
    post_token(
        app,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", token),
            ("client_id", client),
        ],
    )
    .await
}

async fn get_json(app: &Router, path: &str) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    (status, json_body(resp).await)
}

/// `/mcp` behind `require_mcp_bearer` with the OAuth rung, as production mounts it.
fn mcp_app(f: &Fixture) -> Router {
    let pepper = TokenPepper::new("oauth-token-test-pepper");
    let auth = AuthState::new(Some(ROOT.into()))
        .with_multiuser(pepper, f.store.reader.clone(), f.store.writer.clone())
        .with_oauth(f.state.bearer());
    Router::new()
        .nest_service("/mcp", get(|| async { "ok" }))
        .layer(from_fn_with_state(Arc::new(auth), require_mcp_bearer))
}

async fn mcp_status(app: &Router, access: &str) -> StatusCode {
    app.clone()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .header(header::AUTHORIZATION, format!("Bearer {access}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn metadata_documents_describe_the_server() {
    let f = fixture().await;
    for (issuer, path) in [(ISSUER, ""), ("https://m.example/memory", "/memory")] {
        let app = well_known_router(state(&f.store, issuer));
        let prm = json!({
            "resource": format!("{issuer}/mcp"),
            "authorization_servers": [issuer],
            "scopes_supported": ["mcp"],
            "bearer_methods_supported": ["header"],
            "resource_name": "ai-memory",
        });
        let (status, got) = get_json(
            &app,
            &format!("/.well-known/oauth-protected-resource{path}/mcp"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{issuer}");
        assert_eq!(got, prm, "{issuer}");
        let (status, root) = get_json(&app, "/.well-known/oauth-protected-resource").await;
        assert_eq!(status, StatusCode::OK, "{issuer} root");
        assert_eq!(root, prm, "{issuer} root");

        let (status, got) = get_json(
            &app,
            &format!("/.well-known/oauth-authorization-server{path}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{issuer}");
        assert_eq!(
            got,
            json!({
                "issuer": issuer,
                "authorization_endpoint": format!("{issuer}/oauth/authorize"),
                "token_endpoint": format!("{issuer}/oauth/token"),
                "response_types_supported": ["code"],
                "grant_types_supported": ["authorization_code", "refresh_token"],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["none"],
                "client_id_metadata_document_supported": true,
                "authorization_response_iss_parameter_supported": true,
                "scopes_supported": ["mcp"],
            }),
            "{issuer}"
        );
        assert!(!got.to_string().contains("offline_access"));
    }
}

#[tokio::test]
async fn token_endpoint_exchanges_a_code_with_pkce() {
    let f = fixture().await;
    let app = token_router(f.state.clone());
    let code = issue_code(&f).await;
    let resp = post_token(&app, &code_form(&code)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(resp.headers()[header::PRAGMA], "no-cache");
    let v = json_body(resp).await;
    assert_eq!(v["token_type"], "Bearer");
    assert_eq!(v["expires_in"], 3600);
    assert_eq!(v["scope"], "mcp");
    assert!(v["access_token"].as_str().unwrap().starts_with("amo_"));
    assert!(v["refresh_token"].as_str().unwrap().starts_with("amr_"));
}

#[tokio::test]
async fn token_endpoint_errors_follow_rfc6749() {
    let f = fixture().await;
    let app = token_router(f.state.clone());
    let (_, good_refresh) = exchange(&f, &app).await;
    // `None` removes the field, `Some` replaces or adds it. Each case starts
    // from a request that would otherwise succeed, so the one change is what
    // the endpoint has to refuse.
    type Edit<'a> = (&'a str, Option<&'a str>);
    let code_cases: Vec<(&str, Edit, &str)> = vec![
        ("no grant_type", ("grant_type", None), "invalid_request"),
        (
            "unknown grant_type",
            ("grant_type", Some("password")),
            "unsupported_grant_type",
        ),
        ("no code", ("code", None), "invalid_request"),
        ("no redirect_uri", ("redirect_uri", None), "invalid_request"),
        ("no client_id", ("client_id", None), "invalid_request"),
        ("no verifier", ("code_verifier", None), "invalid_request"),
        (
            "other resource",
            ("resource", Some("https://m.example/other")),
            "invalid_target",
        ),
        (
            "extra scope",
            ("scope", Some("mcp offline_access")),
            "invalid_scope",
        ),
        ("other scope", ("scope", Some("admin")), "invalid_scope"),
        (
            "wrong verifier",
            ("code_verifier", Some(BAD_VERIFIER)),
            "invalid_grant",
        ),
        (
            "wrong redirect",
            ("redirect_uri", Some("https://client.example/other")),
            "invalid_grant",
        ),
        (
            "wrong client",
            ("client_id", Some("https://client.example/other.json")),
            "invalid_grant",
        ),
    ];
    for (name, (key, value), want) in code_cases {
        let code = issue_code(&f).await;
        let mut form = code_form(&code);
        form.retain(|(k, _)| *k != key);
        if let Some(value) = value {
            form.push((key, value));
        }
        let resp = post_token(&app, &form).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store", "{name}");
        let v = json_body(resp).await;
        assert_eq!(v["error"], want, "{name}");
        assert!(v["error_description"].is_string(), "{name}");
    }
    // The cases that never reached the store left their codes redeemable.
    let code = issue_code(&f).await;
    assert_eq!(
        post_token(&app, &code_form(&code)).await.status(),
        StatusCode::OK
    );

    let refresh_base = |token| {
        vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", token),
            ("client_id", CLIENT),
        ]
    };
    let refresh_cases: Vec<(&str, Edit, &str)> = vec![
        (
            "no refresh_token",
            ("refresh_token", None),
            "invalid_request",
        ),
        (
            "refresh no client_id",
            ("client_id", None),
            "invalid_request",
        ),
        (
            "refresh other resource",
            ("resource", Some("https://m.example/other")),
            "invalid_target",
        ),
        (
            "refresh extra scope",
            ("scope", Some("mcp admin")),
            "invalid_scope",
        ),
        (
            "unknown refresh token",
            ("refresh_token", Some("amr_unknown")),
            "invalid_grant",
        ),
    ];
    for (name, (key, value), want) in refresh_cases {
        let mut form = refresh_base(good_refresh.as_str());
        form.retain(|(k, _)| *k != key);
        if let Some(value) = value {
            form.push((key, value));
        }
        let resp = post_token(&app, &form).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(json_body(resp).await["error"], want, "{name}");
    }
    // Control: none of the refused requests consumed the refresh token.
    assert_eq!(
        refresh(&app, &good_refresh, CLIENT).await.status(),
        StatusCode::OK
    );
}

/// MCP 2026-07-28: servers SHOULD accept uppercase scheme and host in
/// `resource`, on the code exchange and on a refresh alike.
#[tokio::test]
async fn the_resource_accepts_uppercase_scheme_and_host_only() {
    let f = fixture().await;
    let app = token_router(f.state.clone());
    let code = issue_code(&f).await;
    let mut form = code_form(&code);
    form.push(("resource", "HTTPS://M.EXAMPLE:443/mcp"));
    let resp = post_token(&app, &form).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let refresh_token = json_body(resp).await["refresh_token"]
        .as_str()
        .unwrap()
        .to_owned();

    let refresh_for = |resource| {
        let token = refresh_token.clone();
        let app = app.clone();
        async move {
            post_token(
                &app,
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", token.as_str()),
                    ("client_id", CLIENT),
                    ("resource", resource),
                ],
            )
            .await
        }
    };
    // Another host is another resource, whatever its case.
    let resp = refresh_for("HTTPS://OTHER.EXAMPLE/mcp").await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_body(resp).await["error"], "invalid_target");
    // Control: the refusal did not burn the token, and an uppercase host of
    // this server renews it.
    let resp = refresh_for("https://M.Example/mcp").await;
    assert_eq!(resp.status(), StatusCode::OK);
}

/// An unknown code or refresh token is refused from the reader pool, so
/// anonymous junk never takes a round trip through the single writer (M1).
/// The engine below reads from a store that knows neither secret and writes
/// to one that holds both: if it asked its writer, the writer would redeem
/// them.
#[tokio::test]
async fn unknown_codes_and_refresh_tokens_never_reach_the_writer() {
    let reader_side = fixture().await;
    let writer_side = fixture().await;
    let (_, refresh_token) = exchange(&writer_side, &token_router(writer_side.state.clone())).await;
    let code = issue_code(&writer_side).await;
    let split = OAuthState::new(
        OAuthSettings {
            issuer: Issuer::parse(ISSUER).unwrap(),
            client_origins: Vec::new(),
        },
        reader_side.store.reader.clone(),
        writer_side.store.writer.clone(),
        None,
        None,
        SignInMethods {
            password: true,
            api_key: false,
        },
    );
    let app = token_router(split);
    let resp = post_token(&app, &code_form(&code)).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_body(resp).await["error"], "invalid_grant");
    let resp = refresh(&app, &refresh_token, CLIENT).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_body(resp).await["error"], "invalid_grant");

    // Control: both are live, and redeem where the reader knows them.
    let app = token_router(writer_side.state.clone());
    assert_eq!(
        post_token(&app, &code_form(&code)).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        refresh(&app, &refresh_token, CLIENT).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_replayed_code_revokes_the_grant_it_produced() {
    let f = fixture().await;
    let app = token_router(f.state.clone());
    let mcp = mcp_app(&f);
    let code = issue_code(&f).await;
    let resp = post_token(&app, &code_form(&code)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let access = json_body(resp).await["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(mcp_status(&mcp, &access).await, StatusCode::OK);

    let resp = post_token(&app, &code_form(&code)).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_body(resp).await["error"], "invalid_grant");
    assert_eq!(mcp_status(&mcp, &access).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn refresh_rotation_is_strict() {
    let f = fixture().await;
    let app = token_router(f.state.clone());
    let mcp = mcp_app(&f);
    let (_, old_refresh) = exchange(&f, &app).await;

    let resp = refresh(&app, &old_refresh, CLIENT).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = json_body(resp).await;
    let new_access = v["access_token"].as_str().unwrap().to_owned();
    let new_refresh = v["refresh_token"].as_str().unwrap().to_owned();
    assert_ne!(new_refresh, old_refresh);
    assert_eq!(mcp_status(&mcp, &new_access).await, StatusCode::OK);

    // Presenting the used token is theft detection: it fails and takes the
    // whole grant, including the pair issued by the legitimate rotation.
    let resp = refresh(&app, &old_refresh, CLIENT).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_body(resp).await["error"], "invalid_grant");
    assert_eq!(
        mcp_status(&mcp, &new_access).await,
        StatusCode::UNAUTHORIZED
    );
    let resp = refresh(&app, &new_refresh, CLIENT).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_body(resp).await["error"], "invalid_grant");
}

#[tokio::test]
async fn a_refresh_by_another_client_fails() {
    let f = fixture().await;
    let app = token_router(f.state.clone());
    let (_, refresh_token) = exchange(&f, &app).await;
    let resp = refresh(&app, &refresh_token, "https://client.example/other.json").await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_body(resp).await["error"], "invalid_grant");
    // Control: the right client still renews, so the attempt did not burn it.
    assert_eq!(
        refresh(&app, &refresh_token, CLIENT).await.status(),
        StatusCode::OK
    );
}
