//! Fetching, validating and caching OAuth client metadata documents.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ai_memory_mcp::oauth::{ClientError, ClientOrigin, ClientRegistry};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

/// What the test server answers on one path. `{ORIGIN}` in the body is
/// replaced by the server origin so documents can name their own URL.
#[derive(Clone)]
struct Spec {
    status: u16,
    content_type: &'static str,
    body: String,
    delay: Duration,
    location: Option<String>,
}

fn json(body: &str) -> Spec {
    Spec {
        status: 200,
        content_type: "application/json",
        body: body.to_owned(),
        delay: Duration::ZERO,
        location: None,
    }
}

struct Shared {
    origin: String,
    specs: HashMap<String, Spec>,
    hits: AtomicUsize,
}

async fn handler(State(shared): State<Arc<Shared>>, uri: Uri) -> Response {
    shared.hits.fetch_add(1, Ordering::SeqCst);
    let Some(spec) = shared.specs.get(uri.path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !spec.delay.is_zero() {
        tokio::time::sleep(spec.delay).await;
    }
    let mut resp = (
        StatusCode::from_u16(spec.status).unwrap(),
        spec.body.replace("{ORIGIN}", &shared.origin),
    )
        .into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(spec.content_type),
    );
    if let Some(loc) = &spec.location {
        resp.headers_mut().insert(
            header::LOCATION,
            HeaderValue::from_str(&loc.replace("{ORIGIN}", &shared.origin)).unwrap(),
        );
    }
    resp
}

/// Starts a loopback server; returns its origin and hit counter.
async fn serve(specs: Vec<(&str, Spec)>) -> (String, Arc<Shared>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let shared = Arc::new(Shared {
        origin: origin.clone(),
        specs: specs.into_iter().map(|(p, s)| (p.to_owned(), s)).collect(),
        hits: AtomicUsize::new(0),
    });
    let app = Router::new().fallback(handler).with_state(shared.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (origin, shared)
}

fn registry(origin: &str) -> ClientRegistry {
    ClientRegistry::with_limits(
        vec![ClientOrigin::parse(origin).unwrap()],
        Duration::from_secs(2),
        Duration::from_secs(60),
    )
}

const GOOD: &str = r#"{"client_id":"{ORIGIN}/c.json","client_name":"Claude Code","redirect_uris":["http://localhost/callback","http://127.0.0.1/callback"],"grant_types":["authorization_code","refresh_token"],"response_types":["code"],"token_endpoint_auth_method":"none"}"#;

#[tokio::test]
async fn a_client_outside_the_allowlist_is_refused_without_a_fetch() {
    let (origin, shared) = serve(vec![("/c.json", json(GOOD))]).await;
    let (other, other_shared) = serve(vec![("/c.json", json(GOOD))]).await;
    let reg = registry(&other);
    assert_eq!(
        reg.resolve(&format!("{origin}/c.json")).await.unwrap_err(),
        ClientError::NotAllowed
    );
    let port = other.rsplit(':').next().unwrap();
    let bad_ids = [
        "not a url".to_owned(),
        "/c.json".to_owned(),
        other.clone(),
        format!("{other}/"),
        format!("{other}?/c.json"),
        format!("{other}/?x"),
        format!("{other}/c.json#x"),
        format!("http://u@127.0.0.1:{port}/c.json"),
    ];
    for bad in &bad_ids {
        assert_eq!(
            reg.resolve(bad).await,
            Err(ClientError::NotAllowed),
            "{bad}"
        );
    }
    assert_eq!(shared.hits.load(Ordering::SeqCst), 0);
    assert_eq!(other_shared.hits.load(Ordering::SeqCst), 0);
    // Control: the same server with a real path is fetched.
    reg.resolve(&format!("{other}/c.json")).await.unwrap();
    assert_eq!(other_shared.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_document_whose_client_id_differs_from_its_url_is_refused() {
    let doc = r#"{"client_id":"{ORIGIN}/other.json","redirect_uris":["http://localhost/cb"]}"#;
    let (origin, _) = serve(vec![("/c.json", json(doc))]).await;
    let err = registry(&origin)
        .resolve(&format!("{origin}/c.json"))
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::Invalid(_)), "{err:?}");
}

#[tokio::test]
async fn documents_are_validated() {
    let doc = |extra: &str| format!(r#"{{"client_id":"{{ORIGIN}}/c.json",{extra}}}"#);
    let uris = |u: &str| doc(&format!(r#""redirect_uris":[{u}]"#));
    let mut oversized = json(GOOD);
    oversized.body = format!(
        r#"{{"client_id":"{{ORIGIN}}/c.json","redirect_uris":["http://localhost/cb"],"pad":"{}"}}"#,
        "x".repeat(70 * 1024)
    );
    let mut html = json(GOOD);
    html.content_type = "text/html";
    let mut not_found = json(GOOD);
    not_found.status = 404;
    let mut redirect = json(GOOD);
    redirect.status = 302;
    redirect.location = Some("{ORIGIN}/valid.json".to_owned());
    let valid_target = {
        let mut s = json(GOOD);
        s.body = GOOD.replace("c.json", "valid.json");
        s
    };

    // (name, spec, expectation: None = Unreachable, Some(true) = Invalid)
    let cases: Vec<(&str, Spec, Option<()>)> = vec![
        ("not an object", json("[1,2]"), Some(())),
        (
            "no redirect_uris",
            json(&doc(r#""client_name":"x""#)),
            Some(()),
        ),
        ("empty redirect_uris", json(&uris("")), Some(())),
        (
            "remote http redirect",
            json(&uris(r#""http://evil.example/cb""#)),
            Some(()),
        ),
        (
            "fragment redirect",
            json(&uris(r#""https://claude.ai/cb#x""#)),
            Some(()),
        ),
        (
            "userinfo redirect",
            json(&uris(r#""https://u@claude.ai/cb""#)),
            Some(()),
        ),
        (
            "javascript redirect",
            json(&uris(r#""javascript:alert(1)""#)),
            Some(()),
        ),
        ("non-string redirect", json(&uris("1")), Some(())),
        (
            "client_secret_basic",
            json(&doc(
                r#""redirect_uris":["http://localhost/cb"],"token_endpoint_auth_method":"client_secret_basic""#,
            )),
            Some(()),
        ),
        (
            "grant_types without authorization_code",
            json(&doc(
                r#""redirect_uris":["http://localhost/cb"],"grant_types":["implicit"]"#,
            )),
            Some(()),
        ),
        (
            "response_types without code",
            json(&doc(
                r#""redirect_uris":["http://localhost/cb"],"response_types":["token"]"#,
            )),
            Some(()),
        ),
        ("body over 64 KiB", oversized, Some(())),
        ("html content type", html, Some(())),
        ("404", not_found, None),
        ("302 to a valid document", redirect, None),
    ];
    for (name, spec, invalid) in cases {
        let (origin, _) = serve(vec![
            ("/c.json", spec),
            ("/valid.json", valid_target.clone()),
        ])
        .await;
        let got = registry(&origin).resolve(&format!("{origin}/c.json")).await;
        match invalid {
            Some(()) => assert!(
                matches!(got, Err(ClientError::Invalid(_))),
                "{name}: {got:?}"
            ),
            None => assert_eq!(got, Err(ClientError::Unreachable), "{name}"),
        }
    }

    // Control: the Claude Code document is accepted.
    let (origin, _) = serve(vec![("/c.json", json(GOOD))]).await;
    let meta = registry(&origin)
        .resolve(&format!("{origin}/c.json"))
        .await
        .unwrap();
    assert_eq!(meta.client_id, format!("{origin}/c.json"));
    assert_eq!(meta.client_name.as_deref(), Some("Claude Code"));
    assert_eq!(
        meta.redirect_uris,
        ["http://localhost/callback", "http://127.0.0.1/callback"]
    );
}

#[tokio::test]
async fn a_valid_document_is_cached_and_refetched_after_ttl() {
    let (origin, shared) = serve(vec![("/c.json", json(GOOD))]).await;
    let reg = ClientRegistry::with_limits(
        vec![ClientOrigin::parse(&origin).unwrap()],
        Duration::from_secs(2),
        Duration::from_millis(50),
    );
    let id = format!("{origin}/c.json");
    reg.resolve(&id).await.unwrap();
    reg.resolve(&id).await.unwrap();
    assert_eq!(shared.hits.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(60)).await;
    reg.resolve(&id).await.unwrap();
    assert_eq!(shared.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_hanging_server_times_out_and_is_not_cached() {
    let mut slow = json(GOOD);
    slow.delay = Duration::from_secs(2);
    let (origin, shared) = serve(vec![("/c.json", slow)]).await;
    let reg = ClientRegistry::with_limits(
        vec![ClientOrigin::parse(&origin).unwrap()],
        Duration::from_millis(100),
        Duration::from_secs(60),
    );
    let id = format!("{origin}/c.json");
    let start = Instant::now();
    assert_eq!(reg.resolve(&id).await, Err(ClientError::Unreachable));
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(reg.resolve(&id).await, Err(ClientError::Unreachable));
    assert_eq!(shared.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn client_name_is_trimmed_stripped_and_bounded() {
    let named = |name: &str| {
        json(&format!(
            r#"{{"client_id":"{{ORIGIN}}/c.json","client_name":"{name}","redirect_uris":["http://localhost/cb"]}}"#
        ))
    };
    let long = "a".repeat(300);
    let (origin, _) = serve(vec![("/c.json", named(r"  Claude\u0007  "))]).await;
    let meta = registry(&origin)
        .resolve(&format!("{origin}/c.json"))
        .await
        .unwrap();
    assert_eq!(meta.client_name.as_deref(), Some("Claude"));

    let (origin, _) = serve(vec![("/c.json", named(&long))]).await;
    let meta = registry(&origin)
        .resolve(&format!("{origin}/c.json"))
        .await
        .unwrap();
    assert_eq!(
        meta.client_name.as_deref().map(|n| n.chars().count()),
        Some(100)
    );
}
