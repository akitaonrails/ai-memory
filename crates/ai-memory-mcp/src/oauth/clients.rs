//! Client ID Metadata Documents: fetch, validate and cache.
//!
//! A client names itself by an HTTPS URL; the server fetches the document at
//! that URL to learn the client's redirect URIs. Only origins the operator
//! allow-listed are ever fetched, so a request cannot make the server reach
//! an arbitrary host.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::Semaphore;

use super::ClientOrigin;
use super::config::{client_id_origin, redirect_uri_belongs_to};

/// Largest document body read, so a hostile host cannot make us buffer.
const MAX_DOCUMENT_BYTES: usize = 64 * 1024;
const MAX_CACHE_ENTRIES: usize = 64;
const MAX_NAME_CHARS: usize = 100;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
const TTL: Duration = Duration::from_secs(10 * 60);
/// How long a failed resolution is answered from memory. Short, so a client
/// whose document was briefly unreachable recovers within a minute.
const NEGATIVE_TTL: Duration = Duration::from_secs(60);
/// Documents fetched at once, across all clients. An anonymous `GET` of the
/// authorization page can start a fetch, so this bounds the outbound traffic
/// a stranger can cause; real clients need about one fetch per 10 minutes.
const MAX_CONCURRENT_FETCHES: usize = 4;
/// Cache-miss fetches started per allow-listed origin in any
/// [`ORIGIN_FETCH_WINDOW`]. Every distinct path under an allowed origin is a
/// new `client_id`, so without this an anonymous caller could keep the server
/// fetching from that origin, four at a time, for as long as it liked.
const MAX_ORIGIN_FETCHES_PER_WINDOW: usize = 30;
const ORIGIN_FETCH_WINDOW: Duration = Duration::from_secs(60);

/// Monotonic time source, injectable so tests can move past the TTLs.
pub(crate) type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// What the authorization endpoint needs to know about a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientMetadata {
    /// The document URL, which is the client identifier.
    pub client_id: String,
    /// Sanitised display name, if the document had one.
    pub client_name: Option<String>,
    /// Redirect URIs, each a well-formed `https` URI on the client's own
    /// origin or a loopback `http` URI.
    pub redirect_uris: Vec<String>,
}

/// Why a client could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// The client id is malformed or not under an allowed origin. Nothing was
    /// fetched.
    NotAllowed,
    /// The document could not be fetched (network, timeout, non-2xx status,
    /// redirect), or every fetch slot stayed busy for the whole timeout.
    Unreachable,
    /// The document was fetched but is not acceptable.
    Invalid(&'static str),
}

/// Entries by `client_id`, oldest first, at most [`MAX_CACHE_ENTRIES`].
struct Recent<T>(VecDeque<(String, Instant, T)>);

impl<T: Clone> Recent<T> {
    fn get(&self, client_id: &str, now: Instant, ttl: Duration) -> Option<T> {
        self.0
            .iter()
            .find(|(id, at, _)| id == client_id && now.saturating_duration_since(*at) < ttl)
            .map(|(_, _, value)| value.clone())
    }

    fn put(&mut self, client_id: &str, now: Instant, value: T) {
        self.0.retain(|(id, _, _)| id != client_id);
        while self.0.len() >= MAX_CACHE_ENTRIES {
            self.0.pop_front();
        }
        self.0.push_back((client_id.to_owned(), now, value));
    }
}

struct Inner {
    origins: Vec<ClientOrigin>,
    /// `None` when the HTTP client could not be built: every fetch then fails
    /// as `Unreachable` rather than falling back to a client that follows
    /// redirects.
    http: Option<reqwest::Client>,
    /// The fetch timeout, which also bounds the wait for a fetch slot.
    timeout: Duration,
    clock: Clock,
    fetches: Semaphore,
    /// Start times of recent fetches, keyed by allow-listed origin, so the map
    /// never holds more keys than the operator configured.
    origin_fetches: Mutex<HashMap<String, VecDeque<Instant>>>,
    origin_budget: usize,
    valid: Mutex<Recent<ClientMetadata>>,
    failed: Mutex<Recent<ClientError>>,
}

/// Fetches and caches client metadata documents.
#[derive(Clone)]
pub struct ClientRegistry {
    inner: Arc<Inner>,
}

impl ClientRegistry {
    /// Registry with a 5 s fetch timeout, a 10 minute cache of valid
    /// documents and a 60 s cache of failures.
    #[must_use]
    pub fn new(origins: Vec<ClientOrigin>) -> Self {
        Self::build(
            origins,
            DEFAULT_TIMEOUT,
            Arc::new(Instant::now),
            MAX_ORIGIN_FETCHES_PER_WINDOW,
        )
    }

    /// Registry with a shorter fetch timeout and a clock the test controls.
    #[cfg(test)]
    pub(crate) fn with_clock(origins: Vec<ClientOrigin>, timeout: Duration, clock: Clock) -> Self {
        Self::build(origins, timeout, clock, MAX_ORIGIN_FETCHES_PER_WINDOW)
    }

    /// Like [`Self::with_clock`], with another per-origin fetch budget, for
    /// tests that fetch more documents than one window allows.
    #[cfg(test)]
    pub(crate) fn with_origin_budget(
        origins: Vec<ClientOrigin>,
        timeout: Duration,
        clock: Clock,
        origin_budget: usize,
    ) -> Self {
        Self::build(origins, timeout, clock, origin_budget)
    }

    fn build(
        origins: Vec<ClientOrigin>,
        timeout: Duration,
        clock: Clock,
        origin_budget: usize,
    ) -> Self {
        let http = reqwest::Client::builder()
            // A proxy inherited from the server's environment would carry the
            // fetch by a route the operator never allow-listed.
            .no_proxy()
            // A document that redirects could move the fetch to a host the
            // operator never allow-listed.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .user_agent(format!("ai-memory/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .inspect_err(|e| tracing::error!(error = %e, "building OAuth client HTTP client"))
            .ok();
        Self {
            inner: Arc::new(Inner {
                origins,
                http,
                timeout,
                clock,
                fetches: Semaphore::new(MAX_CONCURRENT_FETCHES),
                origin_fetches: Mutex::new(HashMap::new()),
                origin_budget,
                valid: Mutex::new(Recent(VecDeque::new())),
                failed: Mutex::new(Recent(VecDeque::new())),
            }),
        }
    }

    /// Resolves `client_id` to its validated metadata, from cache when fresh.
    ///
    /// # Errors
    /// [`ClientError::NotAllowed`] when the id is not a URL with a path under
    /// an allowed origin (no request is made), [`ClientError::Unreachable`]
    /// when the fetch fails or no fetch slot frees up within the timeout,
    /// [`ClientError::Invalid`] when the document is refused. A fetched
    /// failure is answered from memory for 60 s; a busy slot or a spent
    /// per-origin fetch budget is not, since neither says anything about the
    /// document.
    pub async fn resolve(&self, client_id: &str) -> Result<ClientMetadata, ClientError> {
        if !self.is_allowed(client_id) {
            return Err(ClientError::NotAllowed);
        }
        if let Some(known) = self.remembered(client_id) {
            return known;
        }
        let http = self.inner.http.as_ref().ok_or(ClientError::Unreachable)?;
        let Ok(Ok(_slot)) =
            tokio::time::timeout(self.inner.timeout, self.inner.fetches.acquire()).await
        else {
            tracing::warn!("OAuth client document fetches are saturated");
            return Err(ClientError::Unreachable);
        };
        // Another request may have fetched this document while we waited.
        if let Some(known) = self.remembered(client_id) {
            return known;
        }
        if !self.take_origin_fetch(client_id) {
            tracing::warn!(
                "OAuth client document fetches for one origin exceed the per-minute budget"
            );
            return Err(ClientError::Unreachable);
        }
        let result = match fetch(http, client_id).await {
            Ok(body) => validate(client_id, &body),
            Err(e) => Err(e),
        };
        let now = (self.inner.clock)();
        // A poisoned lock only means another thread panicked mid-update; the
        // caches are an optimisation, so the result is simply not kept.
        match &result {
            Ok(meta) => {
                if let Ok(mut valid) = self.inner.valid.lock() {
                    valid.put(client_id, now, meta.clone());
                }
            }
            Err(e) => {
                if let Ok(mut failed) = self.inner.failed.lock() {
                    failed.put(client_id, now, e.clone());
                }
            }
        }
        result
    }

    fn is_allowed(&self, client_id: &str) -> bool {
        // `client_id_origin` rejects relative URLs, userinfo, fragments, bad
        // authorities and ids whose only "path" is `/` or a query.
        client_id_origin(client_id)
            .is_some_and(|origin| self.inner.origins.iter().any(|o| o.as_str() == origin))
    }

    /// Spends one fetch from the per-origin budget, or returns false when the
    /// origin already started [`MAX_ORIGIN_FETCHES_PER_WINDOW`] fetches in the
    /// last [`ORIGIN_FETCH_WINDOW`].
    fn take_origin_fetch(&self, client_id: &str) -> bool {
        // `resolve` only gets here for ids `is_allowed` accepted, so the key
        // is always one of the configured origins.
        let Some(origin) = client_id_origin(client_id) else {
            return false;
        };
        let now = (self.inner.clock)();
        let mut map = self
            .inner
            .origin_fetches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let started = map.entry(origin).or_default();
        while started
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= ORIGIN_FETCH_WINDOW)
        {
            started.pop_front();
        }
        if started.len() >= self.inner.origin_budget {
            return false;
        }
        started.push_back(now);
        true
    }

    /// A fresh answer from either cache: a valid document, or the failure a
    /// recent fetch ended in.
    fn remembered(&self, client_id: &str) -> Option<Result<ClientMetadata, ClientError>> {
        let now = (self.inner.clock)();
        let valid = self
            .inner
            .valid
            .lock()
            .ok()
            .and_then(|valid| valid.get(client_id, now, TTL));
        if let Some(meta) = valid {
            return Some(Ok(meta));
        }
        self.inner
            .failed
            .lock()
            .ok()
            .and_then(|failed| failed.get(client_id, now, NEGATIVE_TTL))
            .map(Err)
    }
}

async fn fetch(http: &reqwest::Client, url: &str) -> Result<Vec<u8>, ClientError> {
    let mut resp = http
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| ClientError::Unreachable)?;
    if !resp.status().is_success() {
        return Err(ClientError::Unreachable);
    }
    let is_json = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(is_json_content_type);
    if !is_json {
        return Err(ClientError::Invalid("document is not JSON"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| ClientError::Unreachable)? {
        if body.len().saturating_add(chunk.len()) > MAX_DOCUMENT_BYTES {
            return Err(ClientError::Invalid("document is too large"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn is_json_content_type(value: &str) -> bool {
    let essence = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    essence == "application/json" || essence.ends_with("+json")
}

fn validate(client_id: &str, body: &[u8]) -> Result<ClientMetadata, ClientError> {
    let invalid = ClientError::Invalid;
    let doc: Value = serde_json::from_slice(body).map_err(|_| invalid("document is not JSON"))?;
    let obj = doc
        .as_object()
        .ok_or_else(|| invalid("document is not an object"))?;
    if obj.get("client_id").and_then(Value::as_str) != Some(client_id) {
        return Err(invalid("client_id does not match the document URL"));
    }
    let uris = obj
        .get("redirect_uris")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| invalid("redirect_uris is missing or empty"))?;
    // `resolve` only fetches ids that have an origin.
    let origin = client_id_origin(client_id).ok_or_else(|| invalid("client_id has no origin"))?;
    let mut redirect_uris = Vec::with_capacity(uris.len());
    for uri in uris {
        // Trust is per origin, so any document on an allowed origin names a
        // client; its codes may only go back to that origin (or to this
        // machine, for native apps).
        let uri = uri
            .as_str()
            .filter(|u| redirect_uri_belongs_to(&origin, u))
            .ok_or_else(|| {
                invalid("redirect_uris must be https on the client_id's origin or loopback http")
            })?;
        redirect_uris.push(uri.to_owned());
    }
    // This server only ever authenticates public PKCE clients, so a document
    // may name another method as its preference as long as it also lists
    // `none` as acceptable. ChatGPT's does: it picks the method from the
    // intersection of its list and the server's, and ours offers only `none`.
    // The token endpoint never accepts a secret or a signed assertion.
    if let Some(method) = obj.get("token_endpoint_auth_method")
        && method.as_str() != Some("none")
        && !offers_none(obj.get("token_endpoint_auth_methods_supported"))
    {
        return Err(invalid(
            "token_endpoint_auth_method must be none, or token_endpoint_auth_methods_supported must list none",
        ));
    }
    if !lists(obj.get("grant_types"), "authorization_code") {
        return Err(invalid("grant_types must include authorization_code"));
    }
    if !lists(obj.get("response_types"), "code") {
        return Err(invalid("response_types must include code"));
    }
    let client_name = obj
        .get("client_name")
        .and_then(Value::as_str)
        .map(clean_name)
        .filter(|n| !n.is_empty());
    Ok(ClientMetadata {
        client_id: client_id.to_owned(),
        client_name,
        redirect_uris,
    })
}

/// True when the field is an array of strings that contains `none`.
fn offers_none(field: Option<&Value>) -> bool {
    field.and_then(Value::as_array).is_some_and(|a| {
        a.iter().all(Value::is_string) && a.iter().any(|x| x.as_str() == Some("none"))
    })
}

/// True when the field is absent, or is an array containing `wanted`.
fn lists(field: Option<&Value>, wanted: &str) -> bool {
    match field {
        None => true,
        Some(v) => v
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(wanted))),
    }
}

fn clean_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_NAME_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// When every fetch slot stays taken for the whole timeout, the request
    /// fails as `Unreachable` without reaching the client's host, and the
    /// refusal is not remembered: it says nothing about the document.
    #[tokio::test]
    async fn a_request_that_never_gets_a_fetch_slot_fails_without_fetching() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let document =
            format!(r#"{{"client_id":"{origin}/c.json","redirect_uris":["http://localhost/cb"]}}"#);
        let app = axum::Router::new().fallback(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            let document = document.clone();
            async move {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    document,
                )
            }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let registry = ClientRegistry::with_clock(
            vec![ClientOrigin::parse(&origin).unwrap()],
            Duration::from_secs(1),
            Arc::new(Instant::now),
        );
        let id = format!("{origin}/c.json");

        let held = registry
            .inner
            .fetches
            .acquire_many(u32::try_from(MAX_CONCURRENT_FETCHES).unwrap())
            .await
            .unwrap();
        assert_eq!(registry.resolve(&id).await, Err(ClientError::Unreachable));
        assert_eq!(hits.load(Ordering::SeqCst), 0, "fetched without a slot");

        // Control: once a slot is free the same id is fetched, because the
        // busy refusal was not cached as a failure.
        drop(held);
        assert!(registry.resolve(&id).await.is_ok());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }
}
