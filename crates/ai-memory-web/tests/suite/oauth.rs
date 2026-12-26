//! The OAuth sign-in page renders what the engine says, decides nothing itself
//! and refuses a cross-origin form POST before the engine is reached.
use ai_memory_web::oauth;
use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, State},
    http::{HeaderMap, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

const HOST: &str = "memory.example";
const ORIGIN: &str = "https://memory.example";
const QUERY: &str = "response_type=code&client_id=https%3A%2F%2Fclaude.ai%2Fclient.json&redirect_uri=https%3A%2F%2Fclaude.ai%2Fcb&code_challenge=abc&code_challenge_method=S256&state=xyz&scope=mcp&resource=";
const FORM: &str = "response_type=code&client_id=https%3A%2F%2Fclaude.ai%2Fclient.json&redirect_uri=https%3A%2F%2Fclaude.ai%2Fcb&code_challenge=abc&code_challenge_method=S256&state=xyz&scope=mcp&resource=&method=password&username=ana&password=hunter2";

/// What the stub engine saw.
#[derive(Default)]
struct Seen {
    checks: usize,
    decisions: usize,
    peers: Vec<Option<SocketAddr>>,
    forwarded: Vec<Option<String>>,
    bodies: Vec<Value>,
}

/// A stub engine that counts calls and answers with fixed JSON.
#[derive(Clone)]
struct Engine {
    seen: Arc<Mutex<Seen>>,
    check: (StatusCode, Value),
    decision: (StatusCode, Value),
}

impl Engine {
    fn new() -> Self {
        Self {
            seen: Arc::default(),
            check: (
                StatusCode::OK,
                json!({
                    "client_host": "claude.ai",
                    "client_name": "Claude",
                    "redirect_host": "callback.example",
                    "loopback": false,
                    "methods": {"password": true, "api_key": true},
                    "cancel": "https://claude.ai/cb?error=access_denied&state=xyz",
                }),
            ),
            decision: (
                StatusCode::OK,
                json!({"redirect": "https://claude.ai/cb?code=c0de&state=xyz"}),
            ),
        }
    }
    fn record(&self, peer: Option<SocketAddr>, headers: &HeaderMap, body: Value, check: bool) {
        let mut seen = self.seen.lock().unwrap();
        if check {
            seen.checks += 1;
        } else {
            seen.decisions += 1;
        }
        seen.peers.push(peer);
        seen.forwarded.push(
            headers
                .get("x-forwarded-for")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
        );
        seen.bodies.push(body);
    }
    fn router(&self) -> Router {
        async fn check(State(engine): State<Engine>, request: Request<Body>) -> Response {
            let peer = request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|p| p.0);
            let headers = request.headers().clone();
            let bytes = axum::body::to_bytes(request.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body = serde_json::from_slice(&bytes).unwrap();
            engine.record(peer, &headers, body, true);
            (engine.check.0, Json(engine.check.1.clone())).into_response()
        }
        async fn decision(State(engine): State<Engine>, request: Request<Body>) -> Response {
            let peer = request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|p| p.0);
            let headers = request.headers().clone();
            let bytes = axum::body::to_bytes(request.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body = serde_json::from_slice(&bytes).unwrap();
            engine.record(peer, &headers, body, false);
            (engine.decision.0, Json(engine.decision.1.clone())).into_response()
        }
        Router::new()
            .route("/oauth/v1/authorize/check", post(check))
            .route("/oauth/v1/authorize/decision", post(decision))
            .with_state(self.clone())
    }
    fn counts(&self) -> (usize, usize) {
        let seen = self.seen.lock().unwrap();
        (seen.checks, seen.decisions)
    }
}

fn page(engine: &Engine) -> Router {
    oauth::router("", engine.router())
}

fn get_request(language: &str) -> Request<Body> {
    Request::builder()
        .uri(format!("/oauth/authorize?{QUERY}"))
        .header(header::HOST, HOST)
        .header(header::ACCEPT_LANGUAGE, language)
        .body(Body::empty())
        .unwrap()
}

fn post_request(origin: Option<&str>, fetch_site: Option<&str>, body: &str) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/oauth/authorize")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::HOST, HOST);
    if let Some(origin) = origin {
        builder = builder.header(header::ORIGIN, origin);
    }
    if let Some(site) = fetch_site {
        builder = builder.header("sec-fetch-site", site);
    }
    builder.body(Body::from(body.to_owned())).unwrap()
}

fn same_origin_post(body: &str) -> Request<Body> {
    post_request(Some(ORIGIN), Some("same-origin"), body)
}

async fn text(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 400_000)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The catalog line for `id` in `language`, via the shipped localizer.
fn catalog(language: &str, id: &str) -> String {
    ai_memory_core::i18n::Localizer::new(language.parse().unwrap()).text(id)
}

#[tokio::test]
async fn the_authorize_page_renders_in_every_language() {
    let engine = Engine::new();
    let allow_en = catalog("en", "web-oauth-allow");
    for language in ["en", "pt-BR", "es-AR"] {
        let response = page(&engine).oneshot(get_request(language)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{language}");
        let html = text(response).await;
        let localizer = ai_memory_core::i18n::Localizer::new(language.parse().unwrap());
        let host_sentence = localizer.one("web-oauth-client", "claude.ai");
        assert!(
            html.contains(&host_sentence),
            "{language}: client host sentence"
        );
        // The declared name is a secondary, self-declared line, and the
        // verified host sentence never carries it.
        assert!(
            html.contains(&localizer.one("web-oauth-client-name", "Claude")),
            "{language}: self-declared name line"
        );
        assert!(!host_sentence.contains("Claude"), "{language}");
        assert!(html.contains("callback.example"), "{language}: return host");
        assert_eq!(
            html.matches("<form").count(),
            2,
            "{language}: one per method"
        );
        for name in [
            "response_type",
            "client_id",
            "redirect_uri",
            "code_challenge",
            "code_challenge_method",
            "state",
            "scope",
            "resource",
        ] {
            assert!(
                html.contains(&format!("name=\"{name}\"")),
                "{language}: hidden {name}"
            );
        }
        assert!(
            html.contains(&catalog(language, "web-oauth-allow")),
            "{language}"
        );
        assert!(!html.contains("<script"), "{language}: no script");
        if language != "en" {
            assert!(!html.contains(&allow_en), "{language}: English leaked");
            assert!(!html.contains(&catalog("en", "web-oauth-heading")));
        }
    }
}

#[tokio::test]
async fn the_page_denies_framing_and_caching_and_allows_the_redirect() {
    let engine = Engine::new();
    let responses = [
        page(&engine).oneshot(get_request("en")).await.unwrap(),
        page(&engine).oneshot(same_origin_post(FORM)).await.unwrap(),
        page(&engine)
            .oneshot(post_request(None, None, FORM))
            .await
            .unwrap(),
    ];
    for response in responses {
        let headers = response.headers();
        assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        // Exactly `same-origin`. Under `no-referrer` the Fetch standard
        // ("append a request `Origin` header") makes a browser send
        // `Origin: null` on the form POST, which `same_origin` refuses, so
        // every real sign-in would fail. Do not restore it.
        assert_eq!(headers[header::REFERRER_POLICY], "same-origin");
        let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert_eq!(
            csp,
            "default-src 'none'; style-src 'self'; img-src 'self'; frame-ancestors 'none'; base-uri 'none'"
        );
        assert!(!csp.contains("form-action"));
        assert!(!csp.contains("script-src"));
    }
}

#[tokio::test]
async fn cross_origin_posts_are_refused_before_the_engine_is_called() {
    let engine = Engine::new();
    for (origin, site) in [
        (Some("https://evil.example"), Some("same-origin")),
        (None, Some("same-origin")),
        (Some(ORIGIN), Some("cross-site")),
        (Some(ORIGIN), Some("same-site")),
        // What a browser sends under a `no-referrer` policy, and what a
        // sandboxed or privacy-stripped document sends: never this origin.
        (Some("null"), Some("same-origin")),
        (Some("null"), None),
        // Malformed values never parse into this origin.
        (Some("memory.example"), Some("same-origin")),
        (Some("https://memory.example/oauth"), Some("same-origin")),
        (Some("https://memory.example?x=1"), Some("same-origin")),
        (Some("ftp://memory.example"), Some("same-origin")),
        (
            Some("https://memory.example.evil.example"),
            Some("same-origin"),
        ),
        (Some("https://user@memory.example"), Some("same-origin")),
    ] {
        let response = page(&engine)
            .oneshot(post_request(origin, site, FORM))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "{origin:?} {site:?}"
        );
        assert!(response.headers().get(header::LOCATION).is_none());
    }
    assert_eq!(engine.counts(), (0, 0), "the engine was reached");
    let response = page(&engine).oneshot(same_origin_post(FORM)).await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(engine.counts().1, 1, "the same-origin control reached it");
}

#[tokio::test]
async fn a_successful_decision_redirects_with_303() {
    let engine = Engine::new();
    let response = page(&engine).oneshot(same_origin_post(FORM)).await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[header::LOCATION],
        "https://claude.ai/cb?code=c0de&state=xyz"
    );
    let seen = engine.seen.lock().unwrap();
    let body = &seen.bodies[0];
    assert_eq!(body["method"], "password");
    assert_eq!(body["username"], "ana");
    assert_eq!(body["password"], "hunter2");
    assert_eq!(body["client_id"], "https://claude.ai/client.json");
    assert_eq!(body["resource"], "");
}

#[tokio::test]
async fn engine_errors_rerender_with_a_generic_message() {
    for (status, id) in [
        (StatusCode::UNAUTHORIZED, "web-oauth-invalid-credentials"),
        (StatusCode::TOO_MANY_REQUESTS, "web-oauth-too-many-attempts"),
        (StatusCode::FORBIDDEN, "web-oauth-change-password-first"),
    ] {
        let mut engine = Engine::new();
        engine.decision = (status, json!({"error": "whatever"}));
        let response = page(&engine).oneshot(same_origin_post(FORM)).await.unwrap();
        assert_eq!(response.status(), status);
        assert!(response.headers().get(header::LOCATION).is_none());
        let html = text(response).await;
        assert!(html.contains(&catalog("en", id)), "{status}");
        // The retry keeps the context and the username, never the secret.
        assert!(html.contains("name=\"code_challenge\""));
        assert!(html.contains("value=\"ana\""));
        assert!(!html.contains("hunter2"));
    }
}

/// A failing engine is the server's problem, not the member's: the page
/// answers 502, as `check` does, never the 400 of a bad request.
#[tokio::test]
async fn an_engine_failure_on_the_decision_renders_502() {
    for status in [
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        let mut engine = Engine::new();
        engine.decision = (status, json!({"error": "server_error"}));
        let response = page(&engine).oneshot(same_origin_post(FORM)).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY, "{status}");
        assert!(response.headers().get(header::LOCATION).is_none());
        let html = text(response).await;
        assert!(
            html.contains(&catalog("en", "web-oauth-temporarily-unavailable")),
            "{status}"
        );
        assert!(!html.contains(&catalog("en", "web-oauth-invalid-request")));
    }
    // `check` fails the same way and says the same thing.
    let mut engine = Engine::new();
    engine.check = (
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"error": "server_error"}),
    );
    let response = page(&engine).oneshot(get_request("en")).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(
        text(response)
            .await
            .contains(&catalog("en", "web-oauth-temporarily-unavailable"))
    );
    // Control: a 400 without a redirect is still the bad-request page.
    let mut engine = Engine::new();
    engine.decision = (StatusCode::BAD_REQUEST, json!({"error": "invalid_request"}));
    let response = page(&engine).oneshot(same_origin_post(FORM)).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// Askama's escaping is the XSS guard on a page that takes credentials: a
/// hostile client name from the document and a hostile `state` from the URL
/// render as text, never as markup or a broken attribute.
#[tokio::test]
async fn hostile_client_names_and_state_render_escaped() {
    const NAME: &str = r#""><img src=x onerror=alert(1)>"#;
    const STATE: &str = "a\"b&c#d=e\nf<script>";
    let mut engine = Engine::new();
    engine.check.1["client_name"] = json!(NAME);
    let query = format!(
        "response_type=code&client_id=https%3A%2F%2Fclaude.ai%2Fclient.json&redirect_uri=https%3A%2F%2Fclaude.ai%2Fcb&code_challenge=abc&code_challenge_method=S256&state={}",
        "a%22b%26c%23d%3De%0Af%3Cscript%3E"
    );
    let response = page(&engine)
        .oneshot(
            Request::builder()
                .uri(format!("/oauth/authorize?{query}"))
                .header(header::HOST, HOST)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let html = text(response).await;
    assert!(!html.contains("<img src=x"), "{html}");
    assert!(!html.contains("<script"), "{html}");
    assert!(!html.contains(r#"value="a"b"#), "{html}");
    // The text survives, escaped.
    assert!(html.contains("img src=x onerror=alert(1)"), "{html}");
    assert!(html.contains("&lt;img"), "{html}");
    // The engine still received the state exactly as the client sent it.
    let seen = engine.seen.lock().unwrap();
    assert_eq!(seen.bodies[0]["state"], STATE);
}

#[tokio::test]
async fn an_invalid_client_renders_an_error_page_without_redirecting() {
    let mut engine = Engine::new();
    engine.check = (StatusCode::BAD_REQUEST, json!({"error": "invalid_client"}));
    let response = page(&engine).oneshot(get_request("en")).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(response.headers().get(header::LOCATION).is_none());
    assert!(
        text(response)
            .await
            .contains(&catalog("en", "web-oauth-invalid-request"))
    );
    engine.decision = (
        StatusCode::BAD_REQUEST,
        json!({"error": "invalid_redirect_uri"}),
    );
    let response = page(&engine).oneshot(same_origin_post(FORM)).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(response.headers().get(header::LOCATION).is_none());
}

#[tokio::test]
async fn a_protocol_error_from_the_engine_redirects_to_the_client() {
    let mut engine = Engine::new();
    engine.check = (
        StatusCode::BAD_REQUEST,
        json!({"redirect": "https://claude.ai/cb?error=invalid_request"}),
    );
    let response = page(&engine).oneshot(get_request("en")).await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[header::LOCATION],
        "https://claude.ai/cb?error=invalid_request"
    );
}

#[tokio::test]
async fn the_page_works_under_a_base_path() {
    let engine = Engine::new();
    let router = Router::new().nest("/memory", oauth::router("/memory", engine.router()));
    let request = Request::builder()
        .uri(format!("/memory/oauth/authorize?{QUERY}"))
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let html = text(response).await;
    assert!(html.contains("href=\"/memory/oauth/static/tailwind.css\""));
    assert!(html.contains("action=\"/memory/oauth/authorize\""));
    for asset in ["tailwind.css", "logo.png"] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/memory/oauth/static/{asset}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{asset}");
    }
}

fn from_peer(mut request: Request<Body>, peer: &str) -> Request<Body> {
    request
        .extensions_mut()
        .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    request
}

#[tokio::test]
async fn peer_identity_reaches_the_engine() {
    let engine = Engine::new();
    let mut request = same_origin_post(FORM);
    request
        .headers_mut()
        .insert("x-forwarded-for", "203.0.113.9".parse().unwrap());
    let response = page(&engine)
        .oneshot(from_peer(request, "198.51.100.7:4000"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let seen = engine.seen.lock().unwrap();
    assert_eq!(seen.peers, vec![Some("198.51.100.7:4000".parse().unwrap())]);
    assert_eq!(seen.forwarded, vec![Some("203.0.113.9".to_owned())]);
}

#[tokio::test]
async fn two_peers_reach_the_engine_as_different_peers() {
    let engine = Engine::new();
    for peer in ["198.51.100.7:4000", "192.0.2.44:5000"] {
        page(&engine)
            .oneshot(from_peer(same_origin_post(FORM), peer))
            .await
            .unwrap();
    }
    let seen = engine.seen.lock().unwrap();
    assert_eq!(seen.peers.len(), 2);
    assert_ne!(seen.peers[0], seen.peers[1]);
    assert!(seen.peers.iter().all(Option::is_some));
}
