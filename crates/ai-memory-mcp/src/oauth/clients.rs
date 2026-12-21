//! Client ID Metadata Documents: fetch, validate and cache.
//!
//! A client names itself by an HTTPS URL; the server fetches the document at
//! that URL to learn the client's redirect URIs. Only origins the operator
//! allow-listed are ever fetched, so a request cannot make the server reach
//! an arbitrary host.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::config::is_valid_redirect_uri;
use super::{ClientOrigin, origin_of};

/// Largest document body read, so a hostile host cannot make us buffer.
const MAX_DOCUMENT_BYTES: usize = 64 * 1024;
const MAX_CACHE_ENTRIES: usize = 64;
const MAX_NAME_CHARS: usize = 100;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_TTL: Duration = Duration::from_secs(10 * 60);

/// What the authorization endpoint needs to know about a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientMetadata {
    /// The document URL, which is the client identifier.
    pub client_id: String,
    /// Sanitised display name, if the document had one.
    pub client_name: Option<String>,
    /// Redirect URIs, each a well-formed `https` or loopback `http` URI.
    pub redirect_uris: Vec<String>,
}

/// Why a client could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// The client id is malformed or not under an allowed origin. Nothing was
    /// fetched.
    NotAllowed,
    /// The document could not be fetched (network, timeout, non-2xx status,
    /// redirect).
    Unreachable,
    /// The document was fetched but is not acceptable.
    Invalid(&'static str),
}

struct Inner {
    origins: Vec<ClientOrigin>,
    /// `None` when the HTTP client could not be built: every fetch then fails
    /// as `Unreachable` rather than falling back to a client that follows
    /// redirects.
    http: Option<reqwest::Client>,
    ttl: Duration,
    /// Oldest first; entries are `(client_id, stored_at, metadata)`.
    cache: Mutex<VecDeque<(String, Instant, ClientMetadata)>>,
}

/// Fetches and caches client metadata documents.
#[derive(Clone)]
pub struct ClientRegistry {
    inner: Arc<Inner>,
}

impl ClientRegistry {
    /// Registry with a 5 s fetch timeout and a 10 minute cache.
    #[must_use]
    pub fn new(origins: Vec<ClientOrigin>) -> Self {
        Self::with_limits(origins, DEFAULT_TIMEOUT, DEFAULT_TTL)
    }

    /// Registry with explicit timeout and cache lifetime, for tests.
    #[must_use]
    pub fn with_limits(origins: Vec<ClientOrigin>, timeout: Duration, ttl: Duration) -> Self {
        let http = reqwest::Client::builder()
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
                ttl,
                cache: Mutex::new(VecDeque::new()),
            }),
        }
    }

    /// Resolves `client_id` to its validated metadata, from cache when fresh.
    ///
    /// # Errors
    /// [`ClientError::NotAllowed`] when the id is not a URL with a path under
    /// an allowed origin (no request is made), [`ClientError::Unreachable`]
    /// when the fetch fails, [`ClientError::Invalid`] when the document is
    /// refused. Failures are never cached.
    pub async fn resolve(&self, client_id: &str) -> Result<ClientMetadata, ClientError> {
        if !self.is_allowed(client_id) {
            return Err(ClientError::NotAllowed);
        }
        if let Some(hit) = self.cached(client_id) {
            return Ok(hit);
        }
        let http = self.inner.http.as_ref().ok_or(ClientError::Unreachable)?;
        let body = fetch(http, client_id).await?;
        let meta = validate(client_id, &body)?;
        self.store(meta.clone());
        Ok(meta)
    }

    fn is_allowed(&self, client_id: &str) -> bool {
        // `origin_of` rejects relative URLs, userinfo, fragments and bad
        // authorities, so only the path and the allow-list remain to check.
        let Some(origin) = origin_of(client_id) else {
            return false;
        };
        let after_scheme = client_id.split_once("://").map_or("", |(_, rest)| rest);
        let path = after_scheme.find('/').map_or("", |i| &after_scheme[i..]);
        let has_path = path.len() > 1;
        has_path && self.inner.origins.iter().any(|o| o.as_str() == origin)
    }

    fn cached(&self, client_id: &str) -> Option<ClientMetadata> {
        // A poisoned lock only means another thread panicked mid-update; the
        // cache is an optimisation, so treat it as a miss.
        let cache = self.inner.cache.lock().ok()?;
        cache
            .iter()
            .find(|(id, at, _)| id == client_id && at.elapsed() < self.inner.ttl)
            .map(|(_, _, meta)| meta.clone())
    }

    fn store(&self, meta: ClientMetadata) {
        let Ok(mut cache) = self.inner.cache.lock() else {
            return;
        };
        cache.retain(|(id, _, _)| id != &meta.client_id);
        while cache.len() >= MAX_CACHE_ENTRIES {
            cache.pop_front();
        }
        cache.push_back((meta.client_id.clone(), Instant::now(), meta));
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
    let mut redirect_uris = Vec::with_capacity(uris.len());
    for uri in uris {
        let uri = uri
            .as_str()
            .filter(|u| is_valid_redirect_uri(u))
            .ok_or_else(|| invalid("redirect_uris has an unacceptable entry"))?;
        redirect_uris.push(uri.to_owned());
    }
    if let Some(method) = obj.get("token_endpoint_auth_method")
        && method.as_str() != Some("none")
    {
        return Err(invalid("token_endpoint_auth_method must be none"));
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
