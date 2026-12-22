//! Fetching, validating and caching OAuth client metadata documents.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use std::net::IpAddr;

use ai_memory_mcp::oauth::{Caller, ClientError, ClientOrigin, ClientRegistry, Clock};

/// The caller every single-caller test resolves as.
const PEER: Caller = Caller::Peer(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));

fn peer(last: u8) -> Caller {
    Caller::Peer(IpAddr::from([198, 51, 100, last]))
}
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
    ClientRegistry::new(vec![ClientOrigin::parse(origin).unwrap()])
}

/// A clock that moves only when the test says so, so the cache lifetimes are
/// checked without sleeping.
#[derive(Clone)]
struct ManualClock(Arc<Mutex<Instant>>);

impl ManualClock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Instant::now())))
    }

    fn advance(&self, by: Duration) {
        *self.0.lock().unwrap() += by;
    }

    fn clock(&self) -> Clock {
        let now = self.0.clone();
        Arc::new(move || *now.lock().unwrap())
    }
}

fn registry_with_clock(origin: &str, clock: &ManualClock) -> ClientRegistry {
    ClientRegistry::with_clock(
        vec![ClientOrigin::parse(origin).unwrap()],
        Duration::from_secs(5),
        clock.clock(),
    )
}

const GOOD: &str = r#"{"client_id":"{ORIGIN}/c.json","client_name":"Claude Code","redirect_uris":["http://localhost/callback","http://127.0.0.1/callback"],"grant_types":["authorization_code","refresh_token"],"response_types":["code"],"token_endpoint_auth_method":"none"}"#;

#[tokio::test]
async fn a_client_outside_the_allowlist_is_refused_without_a_fetch() {
    let (origin, shared) = serve(vec![("/c.json", json(GOOD))]).await;
    let (other, other_shared) = serve(vec![("/c.json", json(GOOD))]).await;
    let reg = registry(&other);
    assert_eq!(
        reg.resolve(&format!("{origin}/c.json"), PEER)
            .await
            .unwrap_err(),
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
            reg.resolve(bad, PEER).await,
            Err(ClientError::NotAllowed),
            "{bad}"
        );
    }
    assert_eq!(shared.hits.load(Ordering::SeqCst), 0);
    assert_eq!(other_shared.hits.load(Ordering::SeqCst), 0);
    // Control: the same server with a real path is fetched.
    reg.resolve(&format!("{other}/c.json"), PEER).await.unwrap();
    assert_eq!(other_shared.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_document_whose_client_id_differs_from_its_url_is_refused() {
    let doc = r#"{"client_id":"{ORIGIN}/other.json","redirect_uris":["http://localhost/cb"]}"#;
    let (origin, _) = serve(vec![("/c.json", json(doc))]).await;
    let err = registry(&origin)
        .resolve(&format!("{origin}/c.json"), PEER)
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
            "https redirect off the document's origin",
            json(&uris(r#""https://evil.example/cb""#)),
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
            "private_key_jwt with no list",
            json(&doc(
                r#""redirect_uris":["http://localhost/cb"],"token_endpoint_auth_method":"private_key_jwt""#,
            )),
            Some(()),
        ),
        (
            "private_key_jwt with a list that lacks none",
            json(&doc(
                r#""redirect_uris":["http://localhost/cb"],"token_endpoint_auth_method":"private_key_jwt","token_endpoint_auth_methods_supported":["private_key_jwt"]"#,
            )),
            Some(()),
        ),
        (
            "client_secret_basic with a list that lacks none",
            json(&doc(
                r#""redirect_uris":["http://localhost/cb"],"token_endpoint_auth_method":"client_secret_basic","token_endpoint_auth_methods_supported":["client_secret_basic"]"#,
            )),
            Some(()),
        ),
        (
            "auth methods list that is a string",
            json(&doc(
                r#""redirect_uris":["http://localhost/cb"],"token_endpoint_auth_method":"private_key_jwt","token_endpoint_auth_methods_supported":"none""#,
            )),
            Some(()),
        ),
        (
            "auth methods list with a non-string entry",
            json(&doc(
                r#""redirect_uris":["http://localhost/cb"],"token_endpoint_auth_method":"private_key_jwt","token_endpoint_auth_methods_supported":["none",1]"#,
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
        let got = registry(&origin)
            .resolve(&format!("{origin}/c.json"), PEER)
            .await;
        match invalid {
            Some(()) => assert!(
                matches!(got, Err(ClientError::Invalid(_))),
                "{name}: {got:?}"
            ),
            None => assert_eq!(got, Err(ClientError::Unreachable), "{name}"),
        }
    }

    // Control: the Claude Code document is accepted, also with the charset
    // parameter real servers add to the content type.
    let mut charset = json(GOOD);
    charset.content_type = "application/json; charset=utf-8";
    let (origin, _) = serve(vec![("/c.json", charset)]).await;
    assert!(
        registry(&origin)
            .resolve(&format!("{origin}/c.json"), PEER)
            .await
            .is_ok()
    );
    let (origin, _) = serve(vec![("/c.json", json(GOOD))]).await;
    let meta = registry(&origin)
        .resolve(&format!("{origin}/c.json"), PEER)
        .await
        .unwrap();
    assert_eq!(meta.client_id, format!("{origin}/c.json"));
    assert_eq!(meta.client_name.as_deref(), Some("Claude Code"));
    assert_eq!(
        meta.redirect_uris,
        ["http://localhost/callback", "http://127.0.0.1/callback"]
    );
}

/// ChatGPT's published document: the legacy singular method is
/// `private_key_jwt`, but `none` is in its supported list, so it signs in as a
/// public PKCE client.
const CHATGPT: &str = r#"{"client_id":"{ORIGIN}/oauth/client.json","client_name":"ChatGPT","redirect_uris":["{ORIGIN}/connector_platform_oauth_redirect"],"token_endpoint_auth_method":"private_key_jwt","token_endpoint_auth_methods_supported":["none","private_key_jwt"],"grant_types":["authorization_code","refresh_token","urn:ietf:params:oauth:grant-type:jwt-bearer"],"response_types":["code"]}"#;

/// VS Code's shape: `none`, a loopback redirect and one on its own origin.
const VSCODE: &str = r#"{"client_id":"{ORIGIN}/oauth/client-metadata.json","client_name":"Visual Studio Code","redirect_uris":["http://127.0.0.1:33418/","{ORIGIN}/redirect"],"token_endpoint_auth_method":"none","grant_types":["authorization_code","refresh_token"],"response_types":["code"]}"#;

#[tokio::test]
async fn a_document_that_lists_none_next_to_another_method_is_accepted() {
    let (origin, _) = serve(vec![("/oauth/client.json", json(CHATGPT))]).await;
    let meta = registry(&origin)
        .resolve(&format!("{origin}/oauth/client.json"), PEER)
        .await
        .unwrap();
    assert_eq!(meta.client_name.as_deref(), Some("ChatGPT"));
    assert_eq!(
        meta.redirect_uris,
        [format!("{origin}/connector_platform_oauth_redirect")]
    );

    // Control: VS Code's document, which declares `none`, is accepted.
    let (origin, _) = serve(vec![("/oauth/client-metadata.json", json(VSCODE))]).await;
    let meta = registry(&origin)
        .resolve(&format!("{origin}/oauth/client-metadata.json"), PEER)
        .await
        .unwrap();
    assert_eq!(meta.client_name.as_deref(), Some("Visual Studio Code"));
    assert_eq!(meta.redirect_uris.len(), 2);
}

#[tokio::test]
async fn a_valid_document_is_cached_and_refetched_after_ttl() {
    let (origin, shared) = serve(vec![("/c.json", json(GOOD))]).await;
    let clock = ManualClock::new();
    let reg = registry_with_clock(&origin, &clock);
    let id = format!("{origin}/c.json");
    reg.resolve(&id, PEER).await.unwrap();
    clock.advance(Duration::from_secs(10 * 60 - 1));
    reg.resolve(&id, PEER).await.unwrap();
    assert_eq!(
        shared.hits.load(Ordering::SeqCst),
        1,
        "served from the cache"
    );
    clock.advance(Duration::from_secs(1));
    reg.resolve(&id, PEER).await.unwrap();
    assert_eq!(
        shared.hits.load(Ordering::SeqCst),
        2,
        "refetched after 10 min"
    );
}

/// A failed resolution is answered from memory for a minute, so an anonymous
/// page view cannot make the server fetch the same bad id over and over.
#[tokio::test]
async fn a_failed_resolution_is_not_refetched_for_a_minute() {
    let mut invalid = json(GOOD);
    invalid.body =
        r#"{"client_id":"{ORIGIN}/other.json","redirect_uris":["http://localhost/cb"]}"#.into();
    let (origin, shared) = serve(vec![("/invalid.json", invalid)]).await;
    let clock = ManualClock::new();
    let reg = registry_with_clock(&origin, &clock);
    for (path, refused) in [
        ("/missing.json", ClientError::Unreachable),
        (
            "/invalid.json",
            ClientError::Invalid("client_id does not match the document URL"),
        ),
    ] {
        shared.hits.store(0, Ordering::SeqCst);
        let id = format!("{origin}{path}");
        assert_eq!(reg.resolve(&id, PEER).await, Err(refused.clone()), "{path}");
        clock.advance(Duration::from_secs(59));
        assert_eq!(reg.resolve(&id, PEER).await, Err(refused.clone()), "{path}");
        assert_eq!(
            shared.hits.load(Ordering::SeqCst),
            1,
            "{path}: refetched within the minute"
        );
        // Control: after the minute the document is fetched again.
        clock.advance(Duration::from_secs(1));
        assert_eq!(reg.resolve(&id, PEER).await, Err(refused), "{path}");
        assert_eq!(shared.hits.load(Ordering::SeqCst), 2, "{path}");
    }
}

#[tokio::test]
async fn a_hanging_server_times_out_and_the_failure_is_remembered() {
    let mut slow = json(GOOD);
    slow.delay = Duration::from_secs(2);
    let (origin, shared) = serve(vec![("/c.json", slow)]).await;
    let reg = ClientRegistry::with_clock(
        vec![ClientOrigin::parse(&origin).unwrap()],
        Duration::from_millis(100),
        Arc::new(Instant::now),
    );
    let id = format!("{origin}/c.json");
    let start = Instant::now();
    assert_eq!(reg.resolve(&id, PEER).await, Err(ClientError::Unreachable));
    // Generous: the bound is the 100 ms timeout, not the 2 s handler.
    assert!(start.elapsed() < Duration::from_millis(1500));
    assert_eq!(reg.resolve(&id, PEER).await, Err(ClientError::Unreachable));
    assert_eq!(shared.hits.load(Ordering::SeqCst), 1);
}

/// Past 64 entries the oldest is dropped, for valid documents and failures
/// alike.
#[tokio::test]
async fn the_caches_keep_the_newest_64_entries() {
    let (origin, shared) = serve_many(65).await;
    // This test fetches far more than one origin's per-minute budget.
    let reg = ClientRegistry::with_budgets(
        vec![ClientOrigin::parse(&origin).unwrap()],
        Duration::from_secs(5),
        Arc::new(Instant::now),
        usize::MAX,
        usize::MAX,
    );
    for i in 0..65 {
        reg.resolve(&format!("{origin}/c{i}.json"), PEER)
            .await
            .unwrap();
    }
    assert_eq!(shared.hits.load(Ordering::SeqCst), 65);
    // The newest is still cached; the first one was evicted.
    reg.resolve(&format!("{origin}/c64.json"), PEER)
        .await
        .unwrap();
    assert_eq!(shared.hits.load(Ordering::SeqCst), 65);
    reg.resolve(&format!("{origin}/c0.json"), PEER)
        .await
        .unwrap();
    assert_eq!(shared.hits.load(Ordering::SeqCst), 66);

    // The same bound holds for failures (404s here).
    shared.hits.store(0, Ordering::SeqCst);
    for i in 0..65 {
        let id = format!("{origin}/gone{i}.json");
        assert_eq!(reg.resolve(&id, PEER).await, Err(ClientError::Unreachable));
    }
    assert_eq!(shared.hits.load(Ordering::SeqCst), 65);
    let _ = reg.resolve(&format!("{origin}/gone64.json"), PEER).await;
    assert_eq!(shared.hits.load(Ordering::SeqCst), 65);
    let _ = reg.resolve(&format!("{origin}/gone0.json"), PEER).await;
    assert_eq!(shared.hits.load(Ordering::SeqCst), 66);
}

/// A server answering every `/c{i}.json` with a valid document naming it.
async fn serve_many(n: usize) -> (String, Arc<Shared>) {
    let specs: Vec<(String, Spec)> = (0..n)
        .map(|i| {
            let mut spec = json(GOOD);
            spec.body = GOOD.replace("c.json", &format!("c{i}.json"));
            (format!("/c{i}.json"), spec)
        })
        .collect();
    serve(specs.iter().map(|(p, s)| (p.as_str(), s.clone())).collect()).await
}

/// Each distinct path under an allowed origin is a new `client_id`, so an
/// anonymous caller could otherwise make the server fetch from that origin
/// without end. Past 30 cache-miss fetches in a minute the caller is refused
/// without a request; a cached client keeps resolving, the refusal is not
/// remembered as a failure, and the budget comes back as the window moves.
#[tokio::test]
async fn cache_miss_fetches_per_origin_are_bounded_per_minute() {
    let (origin, shared) = serve_many(32).await;
    let clock = ManualClock::new();
    let reg = registry_with_clock(&origin, &clock);
    for i in 0..30 {
        reg.resolve(&format!("{origin}/c{i}.json"), PEER)
            .await
            .unwrap();
    }
    assert_eq!(shared.hits.load(Ordering::SeqCst), 30);

    // The 31st distinct id in the same minute is refused without a fetch.
    assert_eq!(
        reg.resolve(&format!("{origin}/c30.json"), PEER).await,
        Err(ClientError::Throttled)
    );
    assert_eq!(
        shared.hits.load(Ordering::SeqCst),
        30,
        "fetched past the budget"
    );

    // Control: a cached client still resolves, from memory.
    reg.resolve(&format!("{origin}/c0.json"), PEER)
        .await
        .unwrap();
    assert_eq!(shared.hits.load(Ordering::SeqCst), 30);

    // Once the window has moved on, the refused id is fetched: the refusal
    // was not cached as the document's failure.
    clock.advance(Duration::from_secs(61));
    reg.resolve(&format!("{origin}/c30.json"), PEER)
        .await
        .unwrap();
    assert_eq!(shared.hits.load(Ordering::SeqCst), 31);
}

/// The budget is per caller: one address spending its minute does not stop a
/// second address from getting a document from the same origin fetched.
#[tokio::test]
async fn one_caller_spending_its_budget_does_not_block_another() {
    let (origin, shared) = serve_many(32).await;
    let clock = ManualClock::new();
    let reg = registry_with_clock(&origin, &clock);
    for i in 0..30 {
        reg.resolve(&format!("{origin}/c{i}.json"), peer(1))
            .await
            .unwrap();
    }
    assert_eq!(
        reg.resolve(&format!("{origin}/c30.json"), peer(1)).await,
        Err(ClientError::Throttled)
    );
    assert_eq!(shared.hits.load(Ordering::SeqCst), 30);

    // Another caller, same origin, same minute: fetched.
    reg.resolve(&format!("{origin}/c30.json"), peer(2))
        .await
        .unwrap();
    assert_eq!(shared.hits.load(Ordering::SeqCst), 31);
}

/// Callers with many addresses still meet the per-origin ceiling of 120
/// fetches a minute, and a client the caller vouches for as connected
/// (`Caller::KnownClient`, used only for a `client_id` with a live grant)
/// is fetched past it.
#[tokio::test]
async fn the_origin_ceiling_holds_across_callers_and_spares_known_clients() {
    let (origin, shared) = serve_many(122).await;
    let clock = ManualClock::new();
    let reg = registry_with_clock(&origin, &clock);
    for i in 0..120u8 {
        // Four callers, 30 each: every caller stays within its own budget.
        reg.resolve(&format!("{origin}/c{i}.json"), peer(i / 30))
            .await
            .unwrap();
    }
    assert_eq!(shared.hits.load(Ordering::SeqCst), 120);
    assert_eq!(
        reg.resolve(&format!("{origin}/c120.json"), peer(200)).await,
        Err(ClientError::Throttled),
        "a fresh caller is still held to the origin's ceiling"
    );
    assert_eq!(shared.hits.load(Ordering::SeqCst), 120);

    reg.resolve(&format!("{origin}/c121.json"), Caller::KnownClient)
        .await
        .unwrap();
    assert_eq!(shared.hits.load(Ordering::SeqCst), 121);
}

/// The document fetch must go straight to the allow-listed origin. Through a
/// proxy inherited from the server's environment the request would leave by a
/// route the operator never allow-listed, so the client ignores proxy
/// variables. The child process gets `http_proxy` and friends aimed at a
/// counting server; the document must still come from the origin.
#[tokio::test]
async fn documents_are_fetched_directly_never_through_an_inherited_proxy() {
    const CHILD: &str = "AI_MEMORY_TEST_OAUTH_PROXY_CHILD";
    const ORIGIN: &str = "AI_MEMORY_TEST_OAUTH_PROXY_ORIGIN";
    if std::env::var_os(CHILD).is_some() {
        let origin = std::env::var(ORIGIN).unwrap();
        let meta = registry(&origin)
            .resolve(&format!("{origin}/c.json"), PEER)
            .await
            .unwrap();
        assert_eq!(meta.client_id, format!("{origin}/c.json"));
        return;
    }
    let (origin, origin_shared) = serve(vec![("/c.json", json(GOOD))]).await;
    let (proxy, proxy_shared) = serve(vec![("/c.json", json(GOOD))]).await;
    let home = tempfile::tempdir().unwrap();
    let child_origin = origin.clone();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "integration::oauth_clients::documents_are_fetched_directly_never_through_an_inherited_proxy",
                "--test-threads=1",
            ])
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .envs(
                ["SYSTEMROOT", "WINDIR"]
                    .into_iter()
                    .filter_map(|k| std::env::var_os(k).map(|v| (k, v))),
            )
            .env("HOME", home.path())
            .env("TMPDIR", home.path())
            .env(CHILD, "1")
            .env(ORIGIN, child_origin)
            .env("http_proxy", &proxy)
            .env("HTTP_PROXY", &proxy)
            .env("https_proxy", &proxy)
            .env("HTTPS_PROXY", &proxy)
            .env("all_proxy", &proxy)
            .env("ALL_PROXY", &proxy)
            .env("no_proxy", "")
            .env("NO_PROXY", "")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "isolated proxy child failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        proxy_shared.hits.load(Ordering::SeqCst),
        0,
        "went through the proxy"
    );
    assert_eq!(origin_shared.hits.load(Ordering::SeqCst), 1);
}

/// A document host that holds every request until the test opens the gate,
/// and records how many it held at once.
struct Gated {
    in_flight: AtomicUsize,
    most: AtomicUsize,
    hits: AtomicUsize,
    open: tokio::sync::watch::Receiver<bool>,
    origin: String,
}

async fn gated_handler(State(gated): State<Arc<Gated>>, uri: Uri) -> Response {
    gated.hits.fetch_add(1, Ordering::SeqCst);
    let now = gated.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    gated.most.fetch_max(now, Ordering::SeqCst);
    let mut open = gated.open.clone();
    let _ = open.wait_for(|open| *open).await;
    gated.in_flight.fetch_sub(1, Ordering::SeqCst);
    let body = format!(
        r#"{{"client_id":"{}{}","redirect_uris":["http://localhost/cb"]}}"#,
        gated.origin,
        uri.path()
    );
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

/// Many anonymous page views with distinct client ids under an allowed
/// origin never hold more than four fetches open at once (Ruling R20).
#[tokio::test]
async fn concurrent_fetches_never_exceed_the_cap() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (gate, open) = tokio::sync::watch::channel(false);
    let gated = Arc::new(Gated {
        in_flight: AtomicUsize::new(0),
        most: AtomicUsize::new(0),
        hits: AtomicUsize::new(0),
        open,
        origin: origin.clone(),
    });
    let app = Router::new()
        .fallback(gated_handler)
        .with_state(gated.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    // Long enough that nobody gives up while the gate is shut.
    let reg = ClientRegistry::with_clock(
        vec![ClientOrigin::parse(&origin).unwrap()],
        Duration::from_secs(20),
        Arc::new(Instant::now),
    );
    let tasks: Vec<_> = (0..16)
        .map(|i| {
            let reg = reg.clone();
            let id = format!("{origin}/c{i}.json");
            tokio::spawn(async move { reg.resolve(&id, PEER).await })
        })
        .collect();
    tokio::time::timeout(Duration::from_secs(10), async {
        while gated.in_flight.load(Ordering::SeqCst) < 4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("four fetches should start");
    // Give the other twelve every chance to arrive; the cap keeps them out.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(gated.in_flight.load(Ordering::SeqCst), 4);
    gate.send(true).unwrap();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert_eq!(gated.hits.load(Ordering::SeqCst), 16, "every id was served");
    assert_eq!(
        gated.most.load(Ordering::SeqCst),
        4,
        "more than four in flight"
    );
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
        .resolve(&format!("{origin}/c.json"), PEER)
        .await
        .unwrap();
    assert_eq!(meta.client_name.as_deref(), Some("Claude"));

    let (origin, _) = serve(vec![("/c.json", named(&long))]).await;
    let meta = registry(&origin)
        .resolve(&format!("{origin}/c.json"), PEER)
        .await
        .unwrap();
    assert_eq!(
        meta.client_name.as_deref().map(|n| n.chars().count()),
        Some(100)
    );
}
