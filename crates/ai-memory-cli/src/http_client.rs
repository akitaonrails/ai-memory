//! Shared HTTP-client glue for thin-client CLI subcommands.
//!
//! Every state-touching subcommand (status, search, bootstrap, …) goes
//! through these helpers so URL resolution + bearer-auth handling stays
//! consistent in one place.
//!
//! ## Configuration
//!
//! [`crate::config::Config`] captures `AI_MEMORY_SERVER_URL` and
//! `AI_MEMORY_AUTH_TOKEN` exactly once; this module consumes those values
//! and can fall back to the stored OIDC device-flow token used by native hooks.

use std::fmt;
use std::io::{BufWriter, Read as _, Seek as _, Write as _};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::config::{Config, DEFAULT_SERVER_URL};
use crate::server_profiles::Route;
use ai_memory_web::normalize_prefix;

/// [`ai_memory_hooks::CLIENT_MARKER_HEADER`] value for CLI subcommands.
const CLI_CLIENT_KIND: &str = "cli";

/// Non-success response returned by the configured ai-memory server.
#[derive(Debug)]
pub(crate) struct ServerResponseError {
    i18n: ai_memory_core::i18n::Localizer,
    method: reqwest::Method,
    path: String,
    status: reqwest::StatusCode,
    body: String,
}

impl ServerResponseError {
    #[must_use]
    pub(crate) const fn status(&self) -> reqwest::StatusCode {
        self.status
    }

    #[must_use]
    pub(crate) fn body(&self) -> &str {
        &self.body
    }
}

impl fmt::Display for ServerResponseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let detail = crate::commands::show::terminal_body(&self.body);
        formatter.write_str(&self.i18n.format(
            if detail.trim().is_empty() {
                "cli-http-server-response-empty"
            } else {
                "cli-http-server-response"
            },
            &[
                ("method", self.method.to_string()),
                ("path", self.path.clone()),
                ("status", self.status.to_string()),
                ("detail", detail),
            ],
        ))
    }
}

impl std::error::Error for ServerResponseError {}

fn server_response_error(
    i18n: &ai_memory_core::i18n::Localizer,
    method: reqwest::Method,
    url: &reqwest::Url,
    status: reqwest::StatusCode,
    body: String,
) -> anyhow::Error {
    ServerResponseError {
        i18n: i18n.clone(),
        method,
        path: url.path().to_owned(),
        status,
        body,
    }
    .into()
}

#[cfg(test)]
pub(crate) fn server_response_error_for_test(
    method: reqwest::Method,
    path: &str,
    status: reqwest::StatusCode,
    body: String,
) -> anyhow::Error {
    ServerResponseError {
        i18n: ai_memory_core::i18n::Localizer::default(),
        method,
        path: path.to_owned(),
        status,
        body,
    }
    .into()
}

/// Whether `error` is a 404 for a route this server does not have, as opposed
/// to a route that answered 404 with a JSON `error`, such as a missing project.
pub(crate) fn is_missing_route(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ServerResponseError>()
        .is_some_and(|e| {
            e.status == reqwest::StatusCode::NOT_FOUND
                && serde_json::from_str::<serde_json::Value>(&e.body)
                    .map_or(true, |body| body.get("error").is_none())
        })
}

/// Pass a 2xx response through, else consume the body into a
/// [`ServerResponseError`].
///
/// Only the request path reaches the error, so userinfo and query
/// credentials in the URL never land in a message. `reqwest` does not carry
/// the request method on the response, so callers supply it.
async fn require_success(
    i18n: &ai_memory_core::i18n::Localizer,
    method: reqwest::Method,
    resp: reqwest::Response,
) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let url = resp.url().clone();
    let body = resp.text().await.unwrap_or_default();
    Err(server_response_error(i18n, method, &url, status, body))
}

/// Add endpoint guidance only after a failed managed launch, preserving the
/// original typed error for callers inspecting its status and body.
pub(crate) async fn diagnose_launch_error(
    endpoint: &ServerEndpoint,
    error: anyhow::Error,
) -> anyhow::Error {
    diagnose_launch_error_with_timeout(endpoint, error, PROBE_TIMEOUT).await
}

async fn diagnose_launch_error_with_timeout(
    endpoint: &ServerEndpoint,
    error: anyhow::Error,
    timeout: Duration,
) -> anyhow::Error {
    let response = error.downcast_ref::<ServerResponseError>();
    let unexpected_json = error.downcast_ref::<UnexpectedJsonResponse>().is_some();
    let structured_domain_error = response.is_some_and(|response| {
        serde_json::from_str::<serde_json::Value>(response.body())
            .is_ok_and(|body| body.get("error").is_some())
    });
    let suspicious = response.is_some_and(|response| {
        matches!(
            response.status(),
            reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::METHOD_NOT_ALLOWED
        ) || response.status().is_redirection()
    }) || unexpected_json;
    if !suspicious {
        return error;
    }
    let endpoint_identity = endpoint.identity();
    let Ok(health_url) = reqwest::Url::parse(&format!("{endpoint_identity}/healthz")) else {
        return error;
    };
    // This public probe deliberately carries no bearer or URL credentials and
    // never follows redirects. Timeout also covers a stalled response body.
    let probe = tokio::time::timeout(timeout, async {
        let response = http_client().get(health_url).send().await.ok()?;
        Some(validate_healthz(response).await)
    })
    .await;
    let key = match probe {
        Ok(Some(HealthzValidation::Healthy)) if structured_domain_error => return error,
        Ok(Some(HealthzValidation::Healthy)) if unexpected_json => "cli-http-launch-response-hint",
        Ok(Some(HealthzValidation::Healthy)) => "cli-http-launch-route-hint",
        Ok(Some(HealthzValidation::Unexpected(_))) => "cli-http-launch-endpoint-hint",
        Ok(Some(HealthzValidation::Transport(_))) | Ok(None) | Err(_) => return error,
    };
    let endpoint_display = crate::commands::show::terminal_text(&endpoint_identity);
    error.context(endpoint.i18n.one(key, endpoint_display))
}

#[derive(Debug)]
struct UnexpectedJsonResponse(ai_memory_core::i18n::Localizer);

impl fmt::Display for UnexpectedJsonResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0.text("cli-http-unexpected-json"))
    }
}

impl std::error::Error for UnexpectedJsonResponse {}

/// Outcome of validating the bounded public `/healthz` contract.
pub(crate) enum HealthzValidation {
    /// Endpoint returned 2xx JSON containing `"status": "ok"` within 1 KiB.
    Healthy,
    /// Endpoint answered, but violated the `/healthz` contract.
    Unexpected(String),
    /// Transport error while reading the response body.
    Transport(String),
}

/// Validate the bounded public health contract without exposing foreign bodies.
pub(crate) async fn validate_healthz(mut response: reqwest::Response) -> HealthzValidation {
    if response.status().is_redirection() {
        return HealthzValidation::Unexpected(format!(
            "HTTP {} redirect, which ai-memory does not follow",
            response.status()
        ));
    }
    if !response.status().is_success() {
        return HealthzValidation::Unexpected(format!("HTTP {}", response.status()));
    }
    if !response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
    {
        return HealthzValidation::Unexpected("expected Content-Type application/json".to_owned());
    }
    // A foreign listener can return a whole page (or a stream). Bound its
    // body and never echo it into the terminal.
    let mut body = Vec::new();
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(error) => return HealthzValidation::Transport(error.to_string()),
        };
        if body.len().saturating_add(chunk.len()) > 1024 {
            return HealthzValidation::Unexpected("health response exceeds 1024 bytes".to_owned());
        }
        body.extend_from_slice(&chunk);
    }
    if serde_json::from_slice::<serde_json::Value>(&body).is_ok_and(|value| value["status"] == "ok")
    {
        HealthzValidation::Healthy
    } else {
        HealthzValidation::Unexpected("expected JSON with status \"ok\"".to_owned())
    }
}

/// Resolved server target — origin URL + base-path prefix + optional bearer token.
#[derive(Debug, Clone)]
pub struct ServerEndpoint {
    /// Human error/output language inherited from the command.
    pub i18n: ai_memory_core::i18n::Localizer,
    /// Origin only (scheme + authority), any trailing slash and path
    /// stripped, e.g. `http://127.0.0.1:49374` or `http://192.168.0.90:49374`.
    pub url: String,
    /// Normalised base-path prefix the server is mounted under, e.g.
    /// `/wiki`, or empty when serving at the root. Always either empty or
    /// `/`-prefixed with no trailing slash (normalised by `normalize_prefix`).
    pub base_path: String,
    /// Bearer token when present, else `None`.
    pub auth_token: Option<String>,
    url_configured: bool,
}

impl ServerEndpoint {
    /// Build the endpoint from config, resolving bearer auth and base path.
    ///
    /// Bearer precedence matches hooks: static config/env token first, stored
    /// OIDC device token second, no token last.
    ///
    /// The base-path prefix the server is mounted under, so client routes
    /// resolve as `<origin><base><path>` instead of 404ing) is resolved
    /// from, in order of precedence:
    /// 1. the **path component of `AI_MEMORY_SERVER_URL`** (the remote-client
    ///    case — `http://host:49374/wiki` → origin `http://host:49374`,
    ///    base `/wiki`), then
    /// 2. **`Config::base_path`** (the in-pod case — figment populates the
    ///    field from `AI_MEMORY_BASE_PATH` inside `Config::load`, keeping the
    ///    "one config-read path" invariant; the CLI runs in the same
    ///    container as `serve`, which already reads the same env var via
    ///    clap to nest its router).
    pub async fn from_config_resolving_auth(config: &Config) -> Self {
        let client = http_client();
        let token = crate::auth_bearer::resolve_bearer(
            &client,
            &config.oidc_device_token_path(),
            config.auth.bearer_token.as_deref(),
        )
        .await;
        let mut endpoint = Self::build(
            Some(config.server_url.clone()),
            token,
            config.server_url_configured(),
            Some(config.base_path.clone()).filter(|s| !s.is_empty()),
        );
        endpoint.i18n = config.i18n.clone();
        endpoint
    }

    /// Build the endpoint for a command that works on the checkout it runs
    /// in (#2016): the server the hooks capture to from the same directory.
    ///
    /// Precedence: `AI_MEMORY_SERVER_URL` in the environment, then the server
    /// profile the nearest marker selects (its URL and stored token, never the
    /// config bearer, which belongs to another server), then config, as
    /// [`Self::from_config_resolving_auth`]. `AI_MEMORY_IGNORE_MARKER` skips
    /// the marker here as it does for scope.
    ///
    /// # Errors
    /// A marker that selects a profile which does not resolve fails closed,
    /// like the hook drops the event: falling back to config would send this
    /// checkout's requests to another team's server.
    pub(crate) async fn for_checkout(config: &Config) -> Result<Self> {
        Self::from_checkout_route(config, checkout_route(config)).await
    }

    /// Resolve a selected checkout without borrowing the process cwd or its
    /// Docker scope overrides. Managed pickers launch native host paths.
    pub(crate) async fn for_checkout_at(config: &Config, cwd: &Path) -> Result<Self> {
        Self::from_checkout_route(config, checkout_route_at(config, cwd)).await
    }

    async fn from_checkout_route(config: &Config, route: Route) -> Result<Self> {
        match route {
            Route::InstallDefault => Ok(Self::from_config_resolving_auth(config).await),
            Route::Profile(profile) => {
                let mut endpoint = Self::build(Some(profile.url), Some(profile.token), true, None);
                endpoint.i18n = config.i18n.clone();
                Ok(endpoint)
            }
            Route::Rejected { name, reason } => Err(anyhow::anyhow!(
                "this checkout's .ai-memory.toml selects server profile {}, which was refused \
                 ({}); nothing was sent. Run `ai-memory hook --check-capture` here or \
                 `ai-memory server list` to see why, or set AI_MEMORY_SERVER_URL to choose \
                 a server for this command",
                name.map_or_else(
                    || "(unreadable marker)".to_owned(),
                    |name| format!("`{name}`")
                ),
                reason.as_str(),
            )),
        }
    }

    /// Build for a target the spawning hook already resolved: its URL
    /// (including any mount path, as `install-hooks` rendered it) and the
    /// bearer it authenticates with. No config or environment is consulted.
    #[must_use]
    pub(crate) fn for_hook_target(url: String, token: Option<String>) -> Self {
        Self::build(Some(url), token, true, None)
    }

    /// Build from an explicit URL + token pair (useful for tests that
    /// cannot safely mutate the process environment).
    ///
    /// `url` defaults to `http://127.0.0.1:49374` when `None` or empty;
    /// trailing slashes are stripped. `token` is treated as absent when
    /// `None` or empty. No environment is read — the env base-path fallback
    /// is `None`; use [`from_pair_with_base`] to exercise that path.
    #[must_use]
    #[cfg(test)]
    pub(crate) fn from_pair(url: Option<String>, token: Option<String>) -> Self {
        let url_configured = url.as_deref().is_some_and(|s| !s.is_empty());
        Self::build(url, token, url_configured, None)
    }

    /// Like [`from_pair`] but with an explicit `AI_MEMORY_BASE_PATH` env
    /// fallback value, so the env-fallback branch is testable hermetically.
    #[must_use]
    #[cfg(test)]
    pub(crate) fn from_pair_with_base(
        url: Option<String>,
        token: Option<String>,
        env_base: Option<String>,
    ) -> Self {
        let url_configured = url.as_deref().is_some_and(|s| !s.is_empty());
        Self::build(url, token, url_configured, env_base)
    }

    fn build(
        url: Option<String>,
        token: Option<String>,
        url_configured: bool,
        env_base: Option<String>,
    ) -> Self {
        let raw = url
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_SERVER_URL.to_string());
        let (origin, url_path) = split_origin_and_path(&raw);
        // The URL path component wins over the env var: it is the more
        // explicit, request-target-level statement of where the server is.
        let base_path = if url_path.is_empty() {
            env_base.map_or_else(String::new, |s| normalize_prefix(&s))
        } else {
            normalize_prefix(&url_path)
        };
        Self {
            i18n: ai_memory_core::i18n::Localizer::default(),
            url: origin,
            base_path,
            auth_token: token.filter(|s| !s.is_empty()),
            url_configured,
        }
    }

    /// Join the resolved origin + base-path prefix + a root-absolute route
    /// `path` (e.g. `/admin/status`) into the full request URL. When no base
    /// path is configured this is byte-identical to the old
    /// `format!("{origin}{path}")`.
    pub(crate) fn build_url(&self, path: &str) -> String {
        format!("{}{}{path}", self.url, self.base_path)
    }

    /// Stable, credential-free identity for client-local state tied to this
    /// server. The normalized mount path is part of the identity; bearer
    /// material deliberately is not.
    pub(crate) fn identity(&self) -> String {
        let raw = format!("{}{}", self.url.trim_end_matches('/'), self.base_path);
        let Ok(mut parsed) = reqwest::Url::parse(&raw) else {
            return "<invalid-server-url>".to_owned();
        };
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.set_query(None);
        parsed.set_fragment(None);
        parsed.as_str().trim_end_matches('/').to_owned()
    }

    /// Mark a request to this server as first-party
    /// ([`ai_memory_hooks::CLIENT_MARKER_HEADER`]) and attach the bearer when a
    /// token is set.
    pub(crate) fn authenticate(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let req = req.header(ai_memory_hooks::CLIENT_MARKER_HEADER, CLI_CLIENT_KIND);
        match &self.auth_token {
            Some(t) => req.bearer_auth(t),
            None => req,
        }
    }
}

/// The server route for the directory this command runs in; see
/// [`ServerEndpoint::for_checkout`].
pub(crate) fn checkout_route(config: &Config) -> Route {
    let Some((_, lookup_cwd)) = crate::commands::scope_directories(config) else {
        return Route::InstallDefault;
    };
    checkout_route_at(config, Path::new(&lookup_cwd))
}

/// The same routing policy for an explicitly selected native checkout.
pub(crate) fn checkout_route_at(config: &Config, cwd: &Path) -> Route {
    let env = &config.runtime_env;
    if env.server_url().is_some() || env.ignore_marker() {
        return Route::InstallDefault;
    }
    // The hooks route the harness's logical cwd, so match a profile's roots
    // against the same spelling of this directory (#2016).
    let lookup_cwd = crate::commands::path_util::logical_dir(cwd, env.var_os("PWD").as_deref());
    crate::server_profiles::route_for_cwd(
        &config.data_dir,
        &lookup_cwd.to_string_lossy(),
        env.home_dir().map(Path::new),
    )
}

/// Split a server URL into `(origin, path)` where `origin` is
/// scheme+authority (`http://host:port`) and `path` is everything from the
/// first `/` after the authority (`/wiki`, possibly empty). Trailing slashes
/// are trimmed from both. A URL with no scheme separator is treated as an
/// opaque origin with no path.
pub(crate) fn split_origin_and_path(raw: &str) -> (String, String) {
    let trimmed = raw.trim_end_matches('/');
    if let Some(scheme_end) = trimmed.find("://") {
        let after_scheme = scheme_end + 3;
        if let Some(rel_slash) = trimmed[after_scheme..].find('/') {
            let split = after_scheme + rel_slash;
            return (
                trimmed[..split].to_string(),
                trimmed[split..].trim_end_matches('/').to_string(),
            );
        }
    }
    (trimmed.to_string(), String::new())
}

/// `url` as a log line or error message may print it: without the
/// `user:pass@` userinfo a URL can carry, and never the raw text of one that
/// does not parse (it could hold that userinfo in a form the parser rejects).
pub(crate) fn display_url(url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return "an unparsable URL".to_owned();
    };
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.to_string()
}

/// Whether `url` names a server on this machine: an `http`/`https` URL whose
/// host is `localhost`, an address in `127.0.0.0/8`, or `[::1]`, carrying no
/// user information.
///
/// Parsed the way the HTTP client parses it, so the host checked here is the
/// host a request would reach. Text before an `@` is user information, not
/// the host, and a URL that has any is refused outright rather than
/// interpreted. `localhost.` (trailing dot) is refused too: a fully qualified
/// name can be answered by a DNS server instead of the local resolver. This
/// gates the install's own root token (`config.rs`, `mcp-bridge`), so an
/// unparsable or ambiguous URL is never treated as local.
pub(crate) fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if let Some(v6) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return v6
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|ip| ip.is_loopback());
    }
    host.parse::<std::net::Ipv4Addr>()
        .map_or(host == "localhost", |ip| ip.is_loopback())
}

/// Loopback hosts that always bypass `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY`,
/// even when a sandbox such as ai-jail exports an empty `NO_PROXY`.
const LOOPBACK_NO_PROXY: &str = "localhost,127.0.0.0/8,::1";

fn env_first(env: &(impl Fn(&str) -> Option<String> + ?Sized), names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| env(name).filter(|val| !val.trim().is_empty()))
}

/// Configure `builder` to honor `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and
/// `NO_PROXY` for non-loopback targets while unconditionally bypassing proxies
/// for loopback (`localhost`, `127.0.0.0/8`, `[::1]`).
///
/// Sandboxes such as ai-jail export `HTTP_PROXY` with an empty `NO_PROXY`:
/// loopback servers are reached directly through `--forward-port`, whereas
/// remote/LAN servers approved via `--request-file` (`private_host`) are
/// reached only through that proxy.
pub(crate) fn apply_env_proxies_bypassing_loopback(
    builder: reqwest::ClientBuilder,
    env: &(impl Fn(&str) -> Option<String> + ?Sized),
) -> reqwest::ClientBuilder {
    let http = env_first(env, &["HTTP_PROXY", "http_proxy"]);
    let https = env_first(env, &["HTTPS_PROXY", "https_proxy"]);
    let all = env_first(env, &["ALL_PROXY", "all_proxy"]);
    if http.is_none() && https.is_none() && all.is_none() {
        return builder.no_proxy();
    }
    let merged_no_proxy = match env_first(env, &["NO_PROXY", "no_proxy"]) {
        Some(existing) => format!("{LOOPBACK_NO_PROXY},{existing}"),
        None => LOOPBACK_NO_PROXY.to_owned(),
    };
    let no_proxy = reqwest::NoProxy::from_string(&merged_no_proxy);
    let mut builder = builder.no_proxy();
    if let Some(url) = http
        && let Ok(proxy) = reqwest::Proxy::http(&url)
    {
        builder = builder.proxy(proxy.no_proxy(no_proxy.clone()));
    }
    if let Some(url) = https
        && let Ok(proxy) = reqwest::Proxy::https(&url)
    {
        builder = builder.proxy(proxy.no_proxy(no_proxy.clone()));
    }
    if let Some(url) = all
        && let Ok(proxy) = reqwest::Proxy::all(&url)
    {
        builder = builder.proxy(proxy.no_proxy(no_proxy));
    }
    builder
}

/// Whether a non-loopback `url` has an applicable environment proxy configured.
pub(crate) fn has_proxy_env_for_url(
    url: &str,
    env: &(impl Fn(&str) -> Option<String> + ?Sized),
) -> bool {
    if is_loopback_url(url) {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let scheme_proxy = match parsed.scheme() {
        "http" => env_first(env, &["HTTP_PROXY", "http_proxy"]),
        "https" => env_first(env, &["HTTPS_PROXY", "https_proxy"]),
        _ => None,
    };
    scheme_proxy.is_some() || env_first(env, &["ALL_PROXY", "all_proxy"]).is_some()
}

/// Shared reqwest client for thin-client CLI subcommands. Redirects are
/// disabled so a 3xx from an SSO portal or proxy cannot be followed: JSON
/// GET/POST would otherwise consume a login page, and a 307/308 would replay
/// the body. Loopback targets always bypass environment proxies; remote
/// targets honor `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY`.
pub(crate) fn http_client() -> reqwest::Client {
    apply_env_proxies_bypassing_loopback(
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()),
        &|name| std::env::var(name).ok(),
    )
    .build()
    .unwrap_or_else(|_| reqwest::Client::new())
}

#[derive(Clone, Copy)]
enum JsonMethod {
    Get,
    Patch,
    Post,
}

async fn decode_json_body<T: DeserializeOwned>(
    i18n: &ai_memory_core::i18n::Localizer,
    method: JsonMethod,
    url: &str,
    resp: reqwest::Response,
) -> Result<T> {
    resp.json::<T>().await.map_err(|error| {
        let is_decode = error.is_decode();
        let url = display_url(url);
        let error = match method {
            JsonMethod::Get => {
                anyhow::Error::new(error).context(format!("parsing JSON body from GET {url}"))
            }
            JsonMethod::Patch => {
                anyhow::Error::new(error).context(format!("parsing JSON body from PATCH {url}"))
            }
            JsonMethod::Post => {
                anyhow::Error::new(error).context(format!("parsing JSON body from POST {url}"))
            }
        };
        if is_decode {
            error.context(UnexpectedJsonResponse(i18n.clone()))
        } else {
            error
        }
    })
}

/// GET `<endpoint>{path}` with optional query params, deserialise JSON.
///
/// # Errors
/// Returns an error when the connection fails, the response is non-2xx,
/// or the body can't be deserialised into `T`.
pub async fn get_json<T: DeserializeOwned>(
    endpoint: &ServerEndpoint,
    path: &str,
    query: &[(&str, &str)],
) -> Result<T> {
    let client = http_client();
    let url = endpoint.build_url(path);
    let mut req = client.get(&url);
    if !query.is_empty() {
        req = req.query(query);
    }
    req = endpoint.authenticate(req);
    let resp = req
        .send()
        .await
        .map_err(|e| augment_connect_error(e, endpoint, &url))?;
    let resp = require_success(&endpoint.i18n, reqwest::Method::GET, resp).await?;
    decode_json_body(&endpoint.i18n, JsonMethod::Get, &url, resp).await
}

/// PATCH JSON body to `<endpoint>{path}`, deserialise JSON response.
///
/// # Errors
/// Same as [`get_json`].
pub async fn patch_json<B: Serialize, T: DeserializeOwned>(
    endpoint: &ServerEndpoint,
    path: &str,
    body: &B,
) -> Result<T> {
    let client = http_client();
    let url = endpoint.build_url(path);
    let req = endpoint.authenticate(client.patch(&url).json(body));
    let resp = req
        .send()
        .await
        .map_err(|e| augment_connect_error(e, endpoint, &url))?;
    let resp = require_success(&endpoint.i18n, reqwest::Method::PATCH, resp).await?;
    decode_json_body(&endpoint.i18n, JsonMethod::Patch, &url, resp).await
}

/// POST JSON body to `<endpoint>{path}`, deserialise JSON response.
///
/// # Errors
/// Same as [`get_json`].
pub async fn post_json<B: Serialize, T: DeserializeOwned>(
    endpoint: &ServerEndpoint,
    path: &str,
    body: &B,
) -> Result<T> {
    post_json_with_query(endpoint, path, &[], body).await
}

/// POST JSON and require a successful response without decoding its body.
pub async fn post_json_no_content<B: Serialize>(
    endpoint: &ServerEndpoint,
    path: &str,
    body: &B,
) -> Result<()> {
    let client = http_client();
    let url = endpoint.build_url(path);
    let req = endpoint.authenticate(client.post(&url).json(body));
    let resp = req
        .send()
        .await
        .map_err(|e| augment_connect_error(e, endpoint, &url))?;
    require_success(&endpoint.i18n, reqwest::Method::POST, resp).await?;
    Ok(())
}

/// POST an empty body and require a successful response.
pub async fn post_empty(endpoint: &ServerEndpoint, path: &str) -> Result<()> {
    let client = http_client();
    let url = endpoint.build_url(path);
    let req = endpoint.authenticate(client.post(&url));
    let resp = req
        .send()
        .await
        .map_err(|e| augment_connect_error(e, endpoint, &url))?;
    require_success(&endpoint.i18n, reqwest::Method::POST, resp).await?;
    Ok(())
}

/// POST JSON body to `<endpoint>{path}` with URL-encoded query params.
///
/// # Errors
/// Same as [`post_json`].
pub async fn post_json_with_query<B: Serialize, T: DeserializeOwned>(
    endpoint: &ServerEndpoint,
    path: &str,
    query: &[(&str, &str)],
    body: &B,
) -> Result<T> {
    let client = http_client();
    let url = build_url_with_query(endpoint, path, query)?;
    let req = client.post(&url);
    let req = endpoint.authenticate(req.json(body));
    let resp = req
        .send()
        .await
        .map_err(|e| augment_connect_error(e, endpoint, &url))?;
    let resp = require_success(&endpoint.i18n, reqwest::Method::POST, resp).await?;
    decode_json_body(&endpoint.i18n, JsonMethod::Post, &url, resp).await
}

fn build_url_with_query(
    endpoint: &ServerEndpoint,
    path: &str,
    query: &[(&str, &str)],
) -> Result<String> {
    let mut url = reqwest::Url::parse(&endpoint.build_url(path))?;
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query.iter().copied());
    }
    Ok(url.to_string())
}

/// Turn a low-level reqwest connect/timeout error into a friendlier
/// message that surfaces the resolved server URL. The common cases are
/// "Connection refused", a connect that never completes, and a peer that
/// closes before sending an HTTP response. They all mean the same operator
/// problem: the CLI was pointed at an endpoint where no server answered.
pub(crate) fn augment_connect_error(
    err: reqwest::Error,
    endpoint: &ServerEndpoint,
    url: &str,
) -> anyhow::Error {
    let i18n = &endpoint.i18n;
    if error_chain_indicates_no_answer(&err) {
        let hint = i18n.one(
            if endpoint.url_configured {
                "cli-http-configured-server-hint"
            } else {
                "cli-http-default-server-hint"
            },
            display_url(&endpoint.url),
        );
        anyhow::Error::new(err).context(i18n.two("cli-http-unreachable", display_url(url), hint))
    } else {
        anyhow::Error::new(err).context(i18n.one("cli-http-request-failed", display_url(url)))
    }
}

/// Whether a request failed because nothing answered — a refused connection
/// or a timeout — rather than because the server answered with an error.
pub(crate) fn server_unreachable(err: &anyhow::Error) -> bool {
    let answered = err
        .chain()
        .any(|cause| cause.downcast_ref::<ServerResponseError>().is_some());
    !answered && err.chain().any(error_chain_indicates_no_answer)
}

/// Whether an error chain means "nothing answered at the transport layer".
/// reqwest may classify this as a connect/timeout failure or wrap the socket
/// error deeply. A peer can also accept and close before the HTTP response,
/// which is equally unreachable from the caller's perspective.
fn error_chain_indicates_no_answer(err: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(req) = err.downcast_ref::<reqwest::Error>()
        && (req.is_connect() || req.is_timeout())
    {
        return true;
    }
    let mut src: Option<&dyn std::error::Error> = Some(err);
    while let Some(e) = src {
        if let Some(io) = e.downcast_ref::<std::io::Error>()
            && matches!(
                io.kind(),
                std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::TimedOut
            )
        {
            return true;
        }
        let wording = e.to_string().to_ascii_lowercase();
        if wording.contains("connection refused")
            || wording.contains("connection reset")
            || wording.contains("connection aborted")
            || wording.contains("connection closed before message completed")
            || wording.contains("unexpected eof")
            || wording.contains("broken pipe")
            || wording.contains("timed out")
        {
            return true;
        }
        src = e.source();
    }
    false
}

/// Outcome of a server reachability probe: did anything answer on the
/// configured endpoint?
#[derive(Debug)]
pub(crate) enum ServerProbe {
    /// The server answered. Any HTTP status counts — a build older than
    /// `/healthz` still answers 404/405, and what the probe needs to know is
    /// that something is listening, not that it is healthy.
    Reachable,
    /// Nothing answered (connect error or timeout).
    Unreachable(UnreachableServer),
}

/// A probe nothing answered: the transport error together with the URL the
/// probe actually requested, so a diagnosis cannot name another route (#3335).
#[derive(Debug)]
pub(crate) struct UnreachableServer {
    url: String,
    error: reqwest::Error,
}

impl UnreachableServer {
    /// The underlying transport error.
    #[cfg(test)]
    pub(crate) fn error(&self) -> &reqwest::Error {
        &self.error
    }

    /// [`augment_connect_error`]'s diagnosis, naming the probed `/healthz`
    /// URL (base path included) rather than the route a caller meant to use
    /// next.
    pub(crate) fn into_diagnosis(self, endpoint: &ServerEndpoint) -> anyhow::Error {
        augment_connect_error(self.error, endpoint, &self.url)
    }
}

/// How long a reachability probe waits for an answer. Short on purpose: the
/// probe sits on the launch hot path, so an unresponsive host (a homelab down
/// for maintenance) must be classified in ~2s rather than the OS-level TCP
/// timeout a plain request would pay.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// One probe with the default deadline, as a launch with default settings
/// sends it.
#[cfg(test)]
pub(crate) async fn probe_server(endpoint: &ServerEndpoint) -> ServerProbe {
    probe_server_with_timeout(endpoint, PROBE_TIMEOUT).await
}

/// [`probe_server_with_timeout`] with the default deadline, for a caller that
/// expects or reports a failure itself
/// (polling until a server comes up, or `recover`'s report), so a failed
/// attempt logs at debug instead of warn.
pub(crate) async fn probe_server_quietly(endpoint: &ServerEndpoint) -> ServerProbe {
    probe_server_logged(endpoint, PROBE_TIMEOUT, ProbeFailureLog::Debug).await
}

/// GET `{origin}{base}/healthz` with a short timeout to decide whether a
/// managed launch may proceed without the server.
///
/// Any HTTP response — 200 or 404/405 from a pre-`/healthz` server — means
/// `Reachable`; only connect errors and timeouts mean `Unreachable`. The
/// probe never inspects the body, so it cannot be wrong about health vs
/// absence, only about presence.
///
/// Logs the result and elapsed time: a failure at warn, so it reaches the
/// default log, and an answer at debug (#3336).
async fn probe_server_with_timeout(endpoint: &ServerEndpoint, timeout: Duration) -> ServerProbe {
    probe_server_logged(endpoint, timeout, ProbeFailureLog::Warn).await
}

/// The waits before the first and second retry of a managed launch probe
/// (#3347). `[run] launch_probe_retries` is bounded to this many entries.
pub(crate) const LAUNCH_PROBE_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(100), Duration::from_millis(200)];

/// The managed launch probe: [`probe_server_with_timeout`] with the operator's deadline
/// (`[run] launch_probe_timeout_ms`, #3338) and up to `retries` further
/// attempts after a transport failure (`[run] launch_probe_retries`, #3347).
///
/// Any HTTP answer ends the loop at once. Only this `GET /healthz` is ever
/// repeated; the workstream request that follows a reachable probe is sent
/// once by its caller. A failed attempt that will be retried logs at debug and
/// the retry itself at info, so only the final failure reaches the default log
/// as a warning.
pub(crate) async fn probe_launch_server(
    endpoint: &ServerEndpoint,
    timeout: Duration,
    retries: u32,
) -> ServerProbe {
    let mut attempt: u32 = 0;
    loop {
        let delay = (attempt < retries).then(|| {
            let index = usize::try_from(attempt).unwrap_or(usize::MAX);
            LAUNCH_PROBE_RETRY_DELAYS
                .get(index)
                .copied()
                .unwrap_or(LAUNCH_PROBE_RETRY_DELAYS[LAUNCH_PROBE_RETRY_DELAYS.len() - 1])
        });
        let probe = if delay.is_some() {
            probe_server_logged(endpoint, timeout, ProbeFailureLog::Debug).await
        } else {
            probe_server_with_timeout(endpoint, timeout).await
        };
        let (ServerProbe::Unreachable(_), Some(delay)) = (&probe, delay) else {
            return probe;
        };
        attempt += 1;
        tracing::info!(
            url = %display_url(&endpoint.build_url("/healthz")),
            retry = attempt,
            of = retries,
            delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
            "server health probe failed; retrying"
        );
        tokio::time::sleep(delay).await;
    }
}

/// The level a failed probe logs at.
#[derive(Clone, Copy)]
enum ProbeFailureLog {
    Warn,
    Debug,
}

async fn probe_server_logged(
    endpoint: &ServerEndpoint,
    timeout: Duration,
    failure_log: ProbeFailureLog,
) -> ServerProbe {
    let client = http_client();
    let url = endpoint.build_url("/healthz");
    let started = std::time::Instant::now();
    let result = client.get(&url).timeout(timeout).send().await;
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    // display_url drops any user information; the probe URL has no query.
    let shown = display_url(&url);
    match result {
        Ok(response) => {
            tracing::debug!(
                url = %shown,
                status = response.status().as_u16(),
                elapsed_ms,
                "server health probe answered"
            );
            ServerProbe::Reachable
        }
        Err(error) => {
            let cause = probe_failure_cause(&error);
            let timed_out = error.is_timeout();
            match failure_log {
                ProbeFailureLog::Warn => tracing::warn!(
                    url = %shown,
                    elapsed_ms,
                    timed_out,
                    error = %cause,
                    "server health probe failed"
                ),
                ProbeFailureLog::Debug => tracing::debug!(
                    url = %shown,
                    elapsed_ms,
                    timed_out,
                    error = %cause,
                    "server health probe failed"
                ),
            }
            ServerProbe::Unreachable(UnreachableServer { url, error })
        }
    }
}

/// The transport cause of a failed probe without reqwest's top-level
/// message, which repeats the request URL verbatim (user information
/// included) and is already logged in its stripped form.
fn probe_failure_cause(error: &reqwest::Error) -> String {
    let mut causes = Vec::new();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        causes.push(cause.to_string());
        source = cause.source();
    }
    if !causes.is_empty() {
        causes.join(": ")
    } else if error.is_timeout() {
        "timed out".to_owned()
    } else {
        "request failed".to_owned()
    }
}

/// POST an empty body to `<endpoint>{path}`, streaming the response to `dest`.
///
/// Intended for routes returning gzip archives, such as `POST /admin/backup`.
/// On non-2xx the response body is consumed and returned as an error string.
/// A complete download that is a valid gzip stream atomically replaces the
/// destination path and returns the number of bytes written. A destination
/// symlink is replaced rather than modifying the file it points to. Replacement
/// symlinks and new destinations use private permissions; only existing regular
/// files retain their permissions.
///
/// # Errors
/// Returns an error when the connection fails, the response is non-2xx,
/// the body cannot be read or written, the gzip signature is missing, or the
/// gzip stream is corrupt or truncated.
pub async fn post_to_file(endpoint: &ServerEndpoint, path: &str, dest: &Path) -> Result<u64> {
    let client = http_client();
    let url = endpoint.build_url(path);
    let req = endpoint.authenticate(client.post(&url));
    let resp = req
        .send()
        .await
        .map_err(|e| augment_connect_error(e, endpoint, &url))?;
    let mut resp = require_success(&endpoint.i18n, reqwest::Method::POST, resp).await?;
    let permissions = checked_output_permissions(dest)?;
    let mut temporary = private_output_file(dest)
        .with_context(|| format!("creating temporary output beside {}", dest.display()))?;
    let mut writer = BufWriter::new(temporary.as_file_mut());
    let mut written = 0_u64;
    while let Some(chunk) = resp
        .chunk()
        .await
        .with_context(|| format!("reading response chunk from POST {}", display_url(&url)))?
    {
        writer
            .write_all(&chunk)
            .with_context(|| format!("writing response chunk to {}", dest.display()))?;
        written += chunk.len() as u64;
    }
    writer
        .flush()
        .with_context(|| format!("flushing {}", dest.display()))?;
    drop(writer);
    // A gateway can return a login page with a success status. Check the body
    // because an intermediary may omit or rewrite the media type.
    const GZIP_SIGNATURE: [u8; 3] = [0x1f, 0x8b, 0x08];
    let mut signature = [0; GZIP_SIGNATURE.len()];
    if written >= signature.len() as u64 {
        let staged = temporary.as_file_mut();
        staged
            .rewind()
            .and_then(|()| staged.read_exact(&mut signature))
            .context(endpoint.i18n.text("cli-archive-download-reading-signature"))?;
    }
    if signature != GZIP_SIGNATURE {
        anyhow::bail!("{}", endpoint.i18n.text("cli-archive-download-not-gzip"));
    }
    // The signature only proves the first bytes; a complete body can still
    // carry a corrupt CRC or a truncated trailer, which `restore` would reject
    // after this archive had already replaced a usable one. Decode the staged
    // file to its end — that validates the CRC and length trailer — before the
    // rename. Bounded memory: the inflated output streams into a sink (#2206).
    {
        let staged = temporary.as_file_mut();
        staged
            .rewind()
            .context(endpoint.i18n.text("cli-archive-download-reading-signature"))?;
        let mut decoder = flate2::read::GzDecoder::new(std::io::BufReader::new(staged));
        std::io::copy(&mut decoder, &mut std::io::sink())
            .context(endpoint.i18n.text("cli-archive-download-corrupt-gzip"))?;
    }
    // Keep the staged file private until the complete response passes the check.
    if let Some(permissions) = permissions {
        temporary
            .as_file()
            .set_permissions(permissions)
            .with_context(|| format!("preserving permissions for {}", dest.display()))?;
    }
    temporary
        .as_file()
        .sync_all()
        .with_context(|| format!("syncing temporary output beside {}", dest.display()))?;
    let persisted = temporary
        .persist(dest)
        .map_err(|error| error.error)
        .with_context(|| format!("replacing output file {}", dest.display()))?;
    persisted
        .sync_all()
        .with_context(|| format!("syncing output file {}", dest.display()))?;
    if let Ok(directory) = std::fs::File::open(output_parent(dest)) {
        let _ = directory.sync_all();
    }
    Ok(written)
}

/// Atomic replacement still requires permission to write an existing regular
/// file. Opening without create or truncate checks OS permissions and ACLs
/// without changing the archive before the response is complete.
fn checked_output_permissions(dest: &Path) -> Result<Option<std::fs::Permissions>> {
    match std::fs::symlink_metadata(dest) {
        Ok(metadata) if metadata.file_type().is_symlink() => Ok(None),
        Ok(metadata) if metadata.is_file() => {
            let probe = std::fs::OpenOptions::new()
                .write(true)
                .open(dest)
                .with_context(|| {
                    format!(
                        "checking output file write permission for {}",
                        dest.display()
                    )
                })?;
            drop(probe);
            Ok(Some(metadata.permissions()))
        }
        Ok(metadata) if metadata.is_dir() => {
            anyhow::bail!("output path is a directory: {}", dest.display());
        }
        Ok(_) => anyhow::bail!("output path is not a regular file: {}", dest.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("reading output file permissions"),
    }
}

/// Download beside the destination so publication is an atomic rename on the
/// same filesystem. NamedTempFile removes an incomplete response on every exit.
fn private_output_file(path: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(".ai-memory-download.")
        .tempfile_in(output_parent(path))
}

fn output_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn launch_diagnosis_handles_any_unexpected_service() {
        for (health_status, mime, body, expected) in [
            (
                200,
                "text/html",
                "<title>Unrelated dashboard</title>",
                "Another service may",
            ),
            (200, "text/plain", "not ai-memory", "Another service may"),
            (
                200,
                "application/json",
                r#"{"service":"other"}"#,
                "Another service may",
            ),
            (
                200,
                "application/json",
                r#"{"status":"ok"}"#,
                "proxy forwards",
            ),
            (404, "text/plain", "missing", "Another service may"),
            (200, "application/json", " ", "Another service may"),
            (
                200,
                "application/json",
                &" ".repeat(1025),
                "Another service may",
            ),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let body = body.to_owned();
            let app = axum::Router::new().route(
                "/prefix/healthz",
                axum::routing::get(move |headers: axum::http::HeaderMap| async move {
                    assert!(!headers.contains_key(axum::http::header::AUTHORIZATION));
                    (
                        axum::http::StatusCode::from_u16(health_status).unwrap(),
                        [(axum::http::header::CONTENT_TYPE, mime)],
                        body,
                    )
                }),
            );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let endpoint = ServerEndpoint::from_pair(
                Some(format!("http://user:password@{address}/prefix")),
                Some("private-token".into()),
            );
            let error = server_response_error_for_test(
                reqwest::Method::POST,
                "/prefix/workstream/runs",
                reqwest::StatusCode::METHOD_NOT_ALLOWED,
                String::new(),
            );
            let error = diagnose_launch_error(&endpoint, error).await;
            let message = format!("{error:#}");
            assert!(message.contains(expected), "{message}");
            assert!(
                message.contains(&format!("http://{address}/prefix")),
                "{message}"
            );
            assert!(message.contains("405 Method Not Allowed"));
            assert!(!message.contains("private-token"));
            assert!(!message.contains("user:password"));
            assert!(!message.contains("Unrelated dashboard"));
            assert!(!message.contains("OpenCode"));
            assert_eq!(
                error
                    .downcast_ref::<ServerResponseError>()
                    .unwrap()
                    .status(),
                reqwest::StatusCode::METHOD_NOT_ALLOWED
            );
            server.abort();
        }
    }

    #[tokio::test]
    async fn launch_diagnosis_preserves_structured_and_auth_failures() {
        use std::sync::atomic::AtomicUsize;

        // An unavailable diagnostic endpoint must leave a suspicious error unchanged.
        let unreachable = no_answer_endpoint();
        for (status, body) in [
            (
                reqwest::StatusCode::NOT_FOUND,
                r#"{"error":"missing project"}"#,
            ),
            (reqwest::StatusCode::METHOD_NOT_ALLOWED, ""),
        ] {
            let original = server_response_error_for_test(
                reqwest::Method::POST,
                "/workstream/runs",
                status,
                body.into(),
            );
            let before = original.to_string();
            let error = diagnose_launch_error(&unreachable, original).await;
            assert_eq!(error.to_string(), before);
            assert_eq!(
                error.downcast_ref::<ServerResponseError>().unwrap().body(),
                body
            );
        }

        // Non-suspicious status codes must not even probe `/healthz`.
        let health_hits = Arc::new(AtomicUsize::new(0));
        let hits = health_hits.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/healthz",
            axum::routing::get(move || {
                hits.fetch_add(1, Ordering::SeqCst);
                async { axum::response::Html("<html>foreign</html>") }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
        for (status, body) in [
            (reqwest::StatusCode::CONFLICT, "held lease"),
            (reqwest::StatusCode::UNAUTHORIZED, "unauthorized"),
            (reqwest::StatusCode::FORBIDDEN, "forbidden"),
        ] {
            let original = server_response_error_for_test(
                reqwest::Method::POST,
                "/workstream/runs",
                status,
                body.into(),
            );
            let before = original.to_string();
            let error = diagnose_launch_error(&endpoint, original).await;
            assert_eq!(error.to_string(), before);
            assert_eq!(
                error.downcast_ref::<ServerResponseError>().unwrap().body(),
                body
            );
        }
        assert_eq!(health_hits.load(Ordering::SeqCst), 0);
        server.abort();
    }

    #[tokio::test]
    async fn launch_diagnosis_does_not_trust_a_foreign_json_error_shape() {
        for healthy in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let app = axum::Router::new().route(
                "/healthz",
                axum::routing::get(move || async move {
                    if healthy {
                        (
                            [(axum::http::header::CONTENT_TYPE, "application/json")],
                            r#"{"status":"ok"}"#,
                        )
                    } else {
                        (
                            [(axum::http::header::CONTENT_TYPE, "text/plain")],
                            "another service",
                        )
                    }
                }),
            );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
            let original = server_response_error_for_test(
                reqwest::Method::POST,
                "/workstream/runs",
                reqwest::StatusCode::NOT_FOUND,
                r#"{"error":"not found"}"#.into(),
            );
            let before = original.to_string();
            let error = diagnose_launch_error(&endpoint, original).await;
            if healthy {
                assert_eq!(error.to_string(), before);
            } else {
                assert!(format!("{error:#}").contains("Another service may"));
            }
            assert!(error.downcast_ref::<ServerResponseError>().is_some());
            server.abort();
        }
    }

    #[tokio::test]
    async fn launch_diagnosis_handles_html_success_without_replaying_post() {
        use std::sync::atomic::AtomicUsize;
        let posts = Arc::new(AtomicUsize::new(0));
        let count = posts.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new()
            .route(
                "/workstream/runs",
                axum::routing::post(move || async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    axum::response::Html("<html>foreign service</html>")
                }),
            )
            .route(
                "/healthz",
                axum::routing::get(|| async { axum::response::Html("foreign") }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
        let result: Result<serde_json::Value> = post_json(&endpoint, "/workstream/runs", &()).await;
        let error = diagnose_launch_error(&endpoint, result.unwrap_err()).await;
        let message = format!("{error:#}");
        assert!(message.contains("Another service may"), "{message}");
        assert!(message.contains("parsing JSON body from POST"), "{message}");
        assert!(error.downcast_ref::<UnexpectedJsonResponse>().is_some());
        assert!(error.downcast_ref::<reqwest::Error>().is_some());
        assert_eq!(posts.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn launch_diagnosis_handles_3xx_redirect_on_launch_request() {
        for (status, healthy, expected) in [
            (reqwest::StatusCode::FOUND, false, "Another service may"),
            (
                reqwest::StatusCode::TEMPORARY_REDIRECT,
                true,
                "proxy forwards",
            ),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let app = axum::Router::new().route(
                "/healthz",
                axum::routing::get(move || async move {
                    if healthy {
                        (
                            [(axum::http::header::CONTENT_TYPE, "application/json")],
                            r#"{"status":"ok"}"#,
                        )
                    } else {
                        (
                            [(axum::http::header::CONTENT_TYPE, "text/html")],
                            "<html>foreign</html>",
                        )
                    }
                }),
            );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
            let original = server_response_error_for_test(
                reqwest::Method::POST,
                "/workstream/runs",
                status,
                String::new(),
            );
            let error = diagnose_launch_error(&endpoint, original).await;
            let message = format!("{error:#}");
            assert!(message.contains(expected), "{message}");
            assert_eq!(
                error
                    .downcast_ref::<ServerResponseError>()
                    .unwrap()
                    .status(),
                status
            );
            server.abort();
        }
    }

    #[tokio::test]
    async fn launch_diagnosis_uses_response_hint_for_healthy_200_decode_failure() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new()
            .route(
                "/workstream/runs",
                axum::routing::post(|| async {
                    (
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        r#"{"other":true}"#,
                    )
                }),
            )
            .route(
                "/healthz",
                axum::routing::get(|| async {
                    (
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        r#"{"status":"ok"}"#,
                    )
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
        let result: Result<PrepareFixture> = post_json(&endpoint, "/workstream/runs", &()).await;
        let error = diagnose_launch_error(&endpoint, result.unwrap_err()).await;
        let message = format!("{error:#}");
        assert!(
            message.contains("could not read the managed-workstream response"),
            "{message}"
        );
        assert!(message.contains("may have completed"), "{message}");
        assert!(message.contains("parsing JSON body from POST"), "{message}");
        assert!(
            !message.contains("rejected the managed-workstream request"),
            "{message}"
        );
        assert!(error.downcast_ref::<UnexpectedJsonResponse>().is_some());
        assert!(error.downcast_ref::<reqwest::Error>().is_some());
        server.abort();
    }

    #[tokio::test]
    async fn launch_diagnosis_leaves_original_error_on_mid_body_health_transport_failure() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            assert!(socket.read(&mut buffer).await.unwrap() > 0);
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 40\r\n\r\n{\"status\"",
                )
                .await
                .unwrap();
        });
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
        let original = server_response_error_for_test(
            reqwest::Method::POST,
            "/workstream/runs",
            reqwest::StatusCode::METHOD_NOT_ALLOWED,
            String::new(),
        );
        let before = original.to_string();
        let error = diagnose_launch_error(&endpoint, original).await;
        assert_eq!(error.to_string(), before);
        server.abort();
    }

    #[tokio::test]
    async fn launch_diagnosis_handles_non_html_incompatible_responses() {
        for (mime, body) in [
            ("text/plain", "not JSON"),
            ("application/json", "{broken"),
            ("application/json", r#"{"other":true}"#),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let app = axum::Router::new()
                .route(
                    "/workstream/runs",
                    axum::routing::post(move || async move {
                        ([(axum::http::header::CONTENT_TYPE, mime)], body)
                    }),
                )
                .route(
                    "/healthz",
                    axum::routing::get(|| async { "another service" }),
                );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
            let result: Result<PrepareFixture> =
                post_json(&endpoint, "/workstream/runs", &()).await;
            let error = diagnose_launch_error(&endpoint, result.unwrap_err()).await;
            assert!(format!("{error:#}").contains("Another service may"));
            assert!(error.downcast_ref::<UnexpectedJsonResponse>().is_some());
            assert!(error.downcast_ref::<reqwest::Error>().is_some());
            server.abort();
        }
    }

    #[derive(Debug, serde::Deserialize)]
    struct PrepareFixture {
        #[serde(rename = "required")]
        _required: bool,
    }

    #[tokio::test]
    async fn post_json_accepts_valid_json_with_html_content_type() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/workstream/runs",
            axum::routing::post(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html")],
                    r#"{"prepared":true}"#,
                )
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
        let response: serde_json::Value =
            post_json(&endpoint, "/workstream/runs", &()).await.unwrap();
        assert_eq!(response["prepared"], true);
        server.abort();
    }

    #[tokio::test]
    async fn successful_post_does_not_require_a_health_route() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/workstream/runs",
            axum::routing::post(|| async { axum::Json(serde_json::json!({"prepared": true})) }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
        let response: serde_json::Value =
            post_json(&endpoint, "/workstream/runs", &()).await.unwrap();
        assert_eq!(response["prepared"], true);
        server.abort();
    }

    #[test]
    fn launch_diagnostic_catalogs_cover_both_languages() {
        use ai_memory_core::i18n::{Language, Localizer};
        for language in Language::ALL {
            let i18n = Localizer::new(*language);
            for key in [
                "cli-http-launch-endpoint-hint",
                "cli-http-launch-route-hint",
                "cli-http-launch-response-hint",
            ] {
                let message = i18n.one(key, "http://example.test/prefix/");
                assert!(message.contains("http://example.test/prefix/"), "{message}");
                assert!(!message.contains(key), "missing translation: {message}");
            }
            assert_ne!(
                i18n.text("cli-http-unexpected-json"),
                "cli-http-unexpected-json"
            );
        }
    }

    #[tokio::test]
    async fn launch_diagnosis_does_not_follow_health_redirects() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_url = format!("http://{}/healthz", target.local_addr().unwrap());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/healthz",
            axum::routing::get(
                move || async move { axum::response::Redirect::temporary(&target_url) },
            ),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
        let original = server_response_error_for_test(
            reqwest::Method::POST,
            "/workstream/runs",
            reqwest::StatusCode::METHOD_NOT_ALLOWED,
            String::new(),
        );
        let error = diagnose_launch_error(&endpoint, original).await;
        assert!(format!("{error:#}").contains("proxy routing"));
        assert!(
            tokio::time::timeout(Duration::from_millis(50), target.accept())
                .await
                .is_err()
        );
        server.abort();
    }

    #[tokio::test]
    async fn launch_diagnosis_bounds_a_stalled_health_body() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            assert!(socket.read(&mut buffer).await.unwrap() > 0);
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 20\r\n\r\n").await.unwrap();
            std::future::pending::<()>().await;
        });
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
        let original = server_response_error_for_test(
            reqwest::Method::POST,
            "/workstream/runs",
            reqwest::StatusCode::METHOD_NOT_ALLOWED,
            String::new(),
        );
        let before = original.to_string();
        let started = Instant::now();
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            diagnose_launch_error_with_timeout(&endpoint, original, Duration::from_millis(150)),
        )
        .await
        .unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_secs(2), "elapsed: {elapsed:?}");
        assert_eq!(error.to_string(), before);
        server.abort();
    }

    #[test]
    fn empty_response_error_has_no_dangling_colon() {
        for body in ["", "   \n\t", "\u{00a0}\u{3000}"] {
            let error = server_response_error_for_test(
                reqwest::Method::POST,
                "/workstream/runs",
                reqwest::StatusCode::METHOD_NOT_ALLOWED,
                body.to_owned(),
            );
            assert_eq!(
                error.to_string(),
                "POST /workstream/runs: server returned 405 Method Not Allowed",
                "body={body:?}"
            );
        }
        for body in ["\x1b[31m\x1b[0m", "\x07\r"] {
            let error = server_response_error_for_test(
                reqwest::Method::POST,
                "/workstream/runs",
                reqwest::StatusCode::METHOD_NOT_ALLOWED,
                body.to_owned(),
            );
            let rendered = error.to_string();
            assert!(!rendered.ends_with(": "), "{rendered:?}");
            assert!(!rendered.contains(['\x1b', '\x07', '\r']), "{rendered:?}");
        }
    }

    #[tokio::test]
    async fn get_and_patch_json_surface_unexpected_json_on_html_200() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/admin/status",
            axum::routing::get(|| async { axum::response::Html("<html>foreign</html>") })
                .patch(|| async { axum::response::Html("<html>foreign</html>") }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);

        let get_err = get_json::<serde_json::Value>(&endpoint, "/admin/status", &[])
            .await
            .unwrap_err();
        let get_msg = format!("{get_err:#}");
        assert!(
            get_msg.contains("expected a JSON response matching this command"),
            "{get_msg}"
        );
        assert!(get_msg.contains("parsing JSON body from GET"), "{get_msg}");
        assert!(get_err.downcast_ref::<UnexpectedJsonResponse>().is_some());

        let patch_err = patch_json::<_, serde_json::Value>(&endpoint, "/admin/status", &())
            .await
            .unwrap_err();
        let patch_msg = format!("{patch_err:#}");
        assert!(
            patch_msg.contains("expected a JSON response matching this command"),
            "{patch_msg}"
        );
        assert!(
            patch_msg.contains("parsing JSON body from PATCH"),
            "{patch_msg}"
        );
        assert!(patch_err.downcast_ref::<UnexpectedJsonResponse>().is_some());

        server.abort();
    }

    /// The host checked must be the host a request reaches: user
    /// information before an `@` is refused, never read as the host.
    #[test]
    fn loopback_url_is_decided_by_the_parsed_host() {
        for url in [
            "http://127.0.0.1:49374",
            "http://localhost:49374/mcp",
            "http://LOCALHOST:1",
            "https://localhost",
            "http://[::1]:49374",
            "http://[::1]",
            "http://127.0.0.2:1",
            "http://127.255.255.254/",
        ] {
            assert!(is_loopback_url(url), "{url} is loopback");
        }
        for url in [
            "http://localhost:80@attacker.example/",
            "http://127.0.0.1:1@evil.example/",
            "http://u:p@[::1]:49374@evil.example/",
            "http://user@localhost:49374",
            "http://user:pw@127.0.0.1:49374",
            "http://evil.example#@localhost:1",
            "http://evil.example/?@localhost:1",
            "http://localhost.evil.example",
            "http://127.0.0.1.evil.example",
            "http://localhost.:49374",
            "http://0.0.0.0:49374",
            "http://192.168.1.10:49374",
            "http://[::ffff:127.0.0.1]:49374",
            "ftp://localhost/",
            "localhost:49374",
            "not a url",
            "",
        ] {
            assert!(!is_loopback_url(url), "{url} is not loopback");
        }
    }

    #[test]
    fn has_proxy_env_for_url_ignores_loopback_and_matches_remote_schemes() {
        let env = |pairs: &[(&str, &str)]| {
            let owned: Vec<(String, String)> = pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            move |name: &str| {
                owned
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.clone())
            }
        };
        let http_only = env(&[("HTTP_PROXY", "http://127.0.0.1:8080"), ("NO_PROXY", "")]);
        assert!(!has_proxy_env_for_url("http://127.0.0.1:49374", &http_only));
        assert!(!has_proxy_env_for_url("http://localhost:49374", &http_only));
        assert!(!has_proxy_env_for_url("http://[::1]:49374", &http_only));
        assert!(has_proxy_env_for_url(
            "http://192.168.0.90:49374",
            &http_only
        ));
        assert!(!has_proxy_env_for_url(
            "https://memory.tail00000.ts.net:49374",
            &http_only
        ));

        let https_only = env(&[("HTTPS_PROXY", "http://127.0.0.1:8080")]);
        assert!(has_proxy_env_for_url(
            "https://memory.tail00000.ts.net:49374",
            &https_only
        ));
        assert!(!has_proxy_env_for_url(
            "http://192.168.0.90:49374",
            &https_only
        ));

        let all_only = env(&[("ALL_PROXY", "http://127.0.0.1:8080")]);
        assert!(has_proxy_env_for_url(
            "https://memory.tail00000.ts.net:49374",
            &all_only
        ));
        assert!(!has_proxy_env_for_url("http://127.0.0.1:49374", &all_only));

        let empty = env(&[("HTTP_PROXY", "   "), ("HTTPS_PROXY", "")]);
        assert!(!has_proxy_env_for_url("http://192.168.0.90:49374", &empty));
    }

    #[tokio::test]
    async fn env_proxies_bypass_loopback_but_route_remote_targets_through_proxy() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let loopback_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let loopback_addr = loopback_listener.local_addr().unwrap();
        let loopback_server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = loopback_listener.accept().await {
                let mut buf = [0_u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\ndirect")
                    .await;
            }
        });

        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_url = format!("http://{}", proxy_listener.local_addr().unwrap());
        let proxy_hits = Arc::new(AtomicUsize::new(0));
        let proxy_hits_bg = proxy_hits.clone();
        let proxy_lines = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let proxy_lines_bg = proxy_lines.clone();
        let proxy_server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = proxy_listener.accept().await {
                proxy_hits_bg.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0_u8; 2048];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let first_line = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                proxy_lines_bg.lock().unwrap().push(first_line);
                let _ = stream
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        });

        let client = apply_env_proxies_bypassing_loopback(
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()),
            &|name| match name {
                "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" => Some(proxy_url.clone()),
                "NO_PROXY" => Some(String::new()),
                _ => None,
            },
        )
        .build()
        .unwrap();

        for url in [
            format!("http://127.0.0.1:{}/healthz", loopback_addr.port()),
            format!("http://localhost:{}/healthz", loopback_addr.port()),
        ] {
            let body = client.get(&url).send().await.unwrap().text().await.unwrap();
            assert_eq!(body, "direct", "{url} must bypass HTTP_PROXY");
        }
        assert_eq!(proxy_hits.load(Ordering::SeqCst), 0);

        // Non-loopback HTTPS target opens a CONNECT tunnel through HTTPS_PROXY.
        let _ = client
            .get("https://memory.remote.invalid:49374/healthz")
            .send()
            .await;
        assert_eq!(proxy_hits.load(Ordering::SeqCst), 1);
        let seen = proxy_lines.lock().unwrap();
        assert!(
            seen[0].starts_with("CONNECT memory.remote.invalid:49374 HTTP/"),
            "expected CONNECT tunnel request via HTTPS_PROXY, got {seen:?}"
        );

        proxy_server.abort();
        loopback_server.abort();
    }

    #[test]
    fn only_an_unanswered_request_is_unreachable() {
        let refused =
            anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::ConnectionRefused))
                .context("HTTP request to http://127.0.0.1:1/admin/status failed");
        assert!(server_unreachable(&refused));
        let answered = server_response_error_for_test(
            reqwest::Method::GET,
            "/admin/status",
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            "down for maintenance".to_owned(),
        );
        assert!(!server_unreachable(&answered));
        assert!(!server_unreachable(&anyhow::anyhow!(
            "malformed response body"
        )));
    }

    #[test]
    fn output_write_permission_probe_never_truncates_existing_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("backup.tar.gz");
        std::fs::write(&output, b"previous usable archive").unwrap();
        assert!(
            super::checked_output_permissions(&output)
                .unwrap()
                .is_some()
        );
        assert_eq!(std::fs::read(&output).unwrap(), b"previous usable archive");
    }

    #[cfg(unix)]
    #[test]
    fn downloaded_backup_output_is_private_when_created() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("backup.tar.gz");
        let temporary = private_output_file(&output).unwrap();
        assert!(
            !output.exists(),
            "download is not published before completion"
        );
        assert_eq!(
            temporary.as_file().metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn response_errors_include_method_and_credential_free_path() {
        let url = reqwest::Url::parse(
            "https://username:password@example.test/workstream/runs?access_token=secret",
        )
        .expect("test URL parses");
        let error = server_response_error(
            &ai_memory_core::i18n::Localizer::default(),
            reqwest::Method::POST,
            &url,
            reqwest::StatusCode::NOT_FOUND,
            "missing".to_owned(),
        );

        assert_eq!(
            error.to_string(),
            "POST /workstream/runs: server returned 404 Not Found: missing"
        );
        let structured = error
            .downcast_ref::<ServerResponseError>()
            .expect("response errors retain their structured type");
        assert_eq!(structured.status(), reqwest::StatusCode::NOT_FOUND);
        assert_eq!(structured.body(), "missing");
        assert!(!error.to_string().contains("username"));
        assert!(!error.to_string().contains("password"));
        assert!(!error.to_string().contains("access_token"));
        assert!(!error.to_string().contains("secret"));
    }

    // ----------------------------------------------------------------
    // ServerEndpoint::from_pair
    // ----------------------------------------------------------------

    #[test]
    fn from_pair_defaults_to_loopback_when_none() {
        let ep = ServerEndpoint::from_pair(None, None);
        assert_eq!(ep.url, "http://127.0.0.1:49374");
        assert!(ep.auth_token.is_none());
    }

    #[test]
    fn from_pair_defaults_to_loopback_when_empty() {
        let ep = ServerEndpoint::from_pair(Some(String::new()), None);
        assert_eq!(ep.url, "http://127.0.0.1:49374");
    }

    #[test]
    fn from_pair_strips_trailing_slash() {
        let ep = ServerEndpoint::from_pair(Some("http://10.0.0.1:8080/".to_string()), None);
        assert_eq!(ep.url, "http://10.0.0.1:8080");
    }

    #[test]
    fn from_pair_strips_multiple_trailing_slashes() {
        let ep = ServerEndpoint::from_pair(Some("http://10.0.0.1:8080///".to_string()), None);
        assert_eq!(ep.url, "http://10.0.0.1:8080");
    }

    #[test]
    fn from_pair_empty_token_treated_as_none() {
        let ep = ServerEndpoint::from_pair(None, Some(String::new()));
        assert!(ep.auth_token.is_none());
    }

    #[test]
    fn from_pair_non_empty_token_preserved() {
        let ep = ServerEndpoint::from_pair(None, Some("secret".to_string()));
        assert_eq!(ep.auth_token.as_deref(), Some("secret"));
    }

    #[test]
    fn client_state_identity_normalizes_mounts_and_never_contains_credentials() {
        let first = ServerEndpoint::from_pair(
            Some("http://alice:secret@MEMORY.example:49374/wiki/".to_owned()),
            None,
        );
        let second = ServerEndpoint::from_pair(
            Some("http://memory.example:49374/wiki".to_owned()),
            Some("bearer-secret".to_owned()),
        );

        assert_eq!(first.identity(), second.identity());
        assert!(!first.identity().contains("alice"));
        assert!(!first.identity().contains("secret"));
    }

    // ----------------------------------------------------------------
    // Base-path awareness — graduated from the Docker live exploration of
    // the CLI-client-under-AI_MEMORY_BASE_PATH bug. The server nests every
    // route under `--base-path` (`/wiki/admin/status`), but the thin client
    // baked root-absolute paths (`/admin/status`) → 404. Each test below
    // pins one hypothesis that the live run validated end-to-end.
    // ----------------------------------------------------------------

    /// H1 — no base path configured: the joined URL is byte-identical to the
    /// old `format!("{origin}{path}")`. The regression guard for the OFF-by-
    /// default promise.
    #[test]
    fn build_url_without_base_is_byte_identical() {
        let ep = ServerEndpoint::from_pair(Some("http://h:49374".to_string()), None);
        assert_eq!(ep.base_path, "");
        assert_eq!(ep.build_url("/admin/status"), "http://h:49374/admin/status");
    }

    /// H4/H9 — remote client: the base path comes from the **path component
    /// of the server URL**, which is split off the origin and normalised
    /// (trailing slash trimmed).
    #[test]
    fn server_url_path_becomes_base_path() {
        let ep = ServerEndpoint::from_pair(Some("http://h:49374/wiki".to_string()), None);
        assert_eq!(ep.url, "http://h:49374");
        assert_eq!(ep.base_path, "/wiki");
        assert_eq!(
            ep.build_url("/admin/status"),
            "http://h:49374/wiki/admin/status"
        );

        // Trailing slash on the URL path normalises away (H9).
        let ep = ServerEndpoint::from_pair(Some("http://h:49374/wiki/".to_string()), None);
        assert_eq!(ep.url, "http://h:49374");
        assert_eq!(ep.base_path, "/wiki");
    }

    /// H3 — in-pod client: no path on the server URL, base path falls back to
    /// the `AI_MEMORY_BASE_PATH` env value (passed explicitly here to stay
    /// hermetic).
    #[test]
    fn env_base_path_used_when_url_has_no_path() {
        let ep = ServerEndpoint::from_pair_with_base(None, None, Some("/wiki".to_string()));
        assert_eq!(ep.url, "http://127.0.0.1:49374");
        assert_eq!(ep.base_path, "/wiki");
        assert_eq!(
            ep.build_url("/admin/write-page"),
            "http://127.0.0.1:49374/wiki/admin/write-page"
        );
    }

    /// H8 — precedence: when BOTH a URL path and an env base are present, the
    /// URL path wins (it is the more explicit, request-target-level value).
    #[test]
    fn url_path_wins_over_env_base() {
        let ep = ServerEndpoint::from_pair_with_base(
            Some("http://h:49374/url-base".to_string()),
            None,
            Some("/env-base".to_string()),
        );
        assert_eq!(ep.base_path, "/url-base");
    }

    /// H11 — multi-segment base path is preserved verbatim.
    #[test]
    fn multi_segment_base_path_is_preserved() {
        let ep = ServerEndpoint::from_pair_with_base(None, None, Some("/a/b".to_string()));
        assert_eq!(ep.base_path, "/a/b");
        assert_eq!(
            ep.build_url("/admin/status"),
            "http://127.0.0.1:49374/a/b/admin/status"
        );
    }

    /// H10 — a traversal-y base (`/wiki/../etc`) is neutralised by
    /// `normalize_prefix` to empty (it rejects dot-segments), so the client
    /// falls back to the root rather than emitting `/wiki/../etc/...`. The
    /// client then 404s consistently instead of walking out of the prefix.
    #[test]
    fn traversal_base_path_is_neutralised_to_root() {
        let ep = ServerEndpoint::from_pair_with_base(None, None, Some("/wiki/../etc".to_string()));
        assert_eq!(ep.base_path, "");
        let joined = ep.build_url("/admin/status");
        assert!(
            !joined.contains("/../") && !joined.contains("/etc/admin"),
            "traversal must not leak into the request URL; got {joined}"
        );
        assert_eq!(joined, "http://127.0.0.1:49374/admin/status");
    }

    /// A bare base value without a leading slash is normalised to `/<core>`,
    /// matching the server's own `normalize_prefix` so the two agree.
    #[test]
    fn bare_env_base_gets_leading_slash() {
        let ep = ServerEndpoint::from_pair_with_base(None, None, Some("wiki".to_string()));
        assert_eq!(ep.base_path, "/wiki");
    }

    /// `/` and empty both mean "root" — no prefix added.
    #[test]
    fn root_like_base_values_mean_no_prefix() {
        for raw in ["", "/", "//", "  /  "] {
            let ep = ServerEndpoint::from_pair_with_base(None, None, Some(raw.to_string()));
            assert_eq!(ep.base_path, "", "{raw:?} should normalise to no prefix");
            assert_eq!(
                ep.build_url("/admin/status"),
                "http://127.0.0.1:49374/admin/status"
            );
        }
    }

    #[test]
    fn build_url_with_query_url_encodes_values() {
        let ep = ServerEndpoint::from_pair(Some("http://h:49374/wiki".to_string()), None);
        let url = super::build_url_with_query(
            &ep,
            "/admin/pending-writes/id/approve",
            &[("workspace", "default workspace"), ("project", "a/b & c")],
        )
        .unwrap();
        assert_eq!(
            url,
            "http://h:49374/wiki/admin/pending-writes/id/approve?workspace=default+workspace&project=a%2Fb+%26+c"
        );
    }

    // ----------------------------------------------------------------
    // split_origin_and_path
    // ----------------------------------------------------------------

    #[test]
    fn split_origin_and_path_cases() {
        assert_eq!(
            split_origin_and_path("http://h:49374"),
            ("http://h:49374".to_string(), String::new())
        );
        assert_eq!(
            split_origin_and_path("http://h:49374/"),
            ("http://h:49374".to_string(), String::new())
        );
        assert_eq!(
            split_origin_and_path("http://h:49374/wiki"),
            ("http://h:49374".to_string(), "/wiki".to_string())
        );
        assert_eq!(
            split_origin_and_path("http://h:49374/wiki/"),
            ("http://h:49374".to_string(), "/wiki".to_string())
        );
        assert_eq!(
            split_origin_and_path("https://h:49374/a/b"),
            ("https://h:49374".to_string(), "/a/b".to_string())
        );
        // No scheme separator → opaque origin, no path split.
        assert_eq!(
            split_origin_and_path("127.0.0.1:49374"),
            ("127.0.0.1:49374".to_string(), String::new())
        );
    }

    // ----------------------------------------------------------------
    // ServerEndpoint::authenticate
    // ----------------------------------------------------------------

    #[test]
    fn authenticate_no_token_sets_only_the_client_marker() {
        let ep = ServerEndpoint::from_pair(None, None);
        let client = reqwest::Client::new();
        // Build a request, authenticate it, then build to inspect.
        let req = ep
            .authenticate(client.get("http://localhost"))
            .build()
            .unwrap();
        // No Authorization header should be present.
        assert!(
            req.headers().get("authorization").is_none(),
            "no Authorization header expected"
        );
        // An unauthenticated server reached by a LAN name refuses a handoff
        // fetch without the marker, so every CLI request carries it.
        assert_eq!(
            req.headers()
                .get(ai_memory_hooks::CLIENT_MARKER_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("cli")
        );
    }

    #[test]
    fn authenticate_with_token_sets_bearer_header() {
        let ep = ServerEndpoint::from_pair(None, Some("tok123".to_string()));
        let client = reqwest::Client::new();
        let req = ep
            .authenticate(client.get("http://localhost"))
            .build()
            .unwrap();
        let auth = req
            .headers()
            .get("authorization")
            .expect("Authorization header must be set")
            .to_str()
            .unwrap();
        assert_eq!(auth, "Bearer tok123");
    }

    // ----------------------------------------------------------------
    // Server reachability probe
    // ----------------------------------------------------------------

    /// Keep a listener bound and close every accepted connection so parallel
    /// tests cannot reuse an allegedly closed ephemeral port.
    fn no_answer_endpoint() -> ServerEndpoint {
        ServerEndpoint::from_pair(Some(ai_memory_test_support::dead_http_endpoint()), None)
    }

    #[tokio::test]
    async fn probe_reports_an_accept_then_close_peer_as_unreachable_with_the_diagnosis() {
        let endpoint = no_answer_endpoint();
        let ServerProbe::Unreachable(error) = probe_server(&endpoint).await else {
            panic!("a peer that closes before responding must be Unreachable");
        };
        let augmented = error.into_diagnosis(&endpoint);
        let message = format!("{augmented:#}");
        assert!(
            message.contains("could not reach"),
            "the probe error must feed augment_connect_error: {message}"
        );
        assert!(
            message.contains(&endpoint.url),
            "the diagnosis names the resolved server URL: {message}"
        );
    }

    /// A connect that is accepted but never answered ends as a reqwest
    /// timeout — the variant windows-latest produces when its firewall
    /// drops a loopback connect instead of refusing it. The operator
    /// problem ("nothing at this URL") is identical to a refusal, so the
    /// diagnosis must be too.
    #[tokio::test]
    async fn probe_timeout_error_carries_the_same_reachability_diagnosis() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            // Accept connections and hold them open without answering: the
            // client's only way out is its own timeout.
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);

        let ServerProbe::Unreachable(error) =
            probe_server_with_timeout(&endpoint, Duration::from_millis(150)).await
        else {
            panic!("an accept-and-hold socket must end Unreachable via the probe timeout");
        };
        assert!(
            error.error().is_timeout(),
            "accept-and-hold must produce the timeout variant, got: {error:?}"
        );
        let augmented = error.into_diagnosis(&endpoint);
        let message = format!("{augmented:#}");
        assert!(
            message.contains("could not reach"),
            "the timeout variant must keep the reachability diagnosis: {message}"
        );
        assert!(
            message.contains(&endpoint.url),
            "the diagnosis names the resolved server URL: {message}"
        );
    }

    /// #3335: the diagnosis names the URL the probe requested, mount prefix
    /// included, in its first line, the one an operator searches proxy
    /// logs for.
    #[tokio::test]
    async fn probe_diagnosis_names_the_probed_healthz_url_with_the_prefix() {
        let endpoint = ServerEndpoint::from_pair(
            Some(format!(
                "{}/memory",
                ai_memory_test_support::dead_http_endpoint()
            )),
            None,
        );
        let ServerProbe::Unreachable(error) = probe_server(&endpoint).await else {
            panic!("a peer that closes before responding must be Unreachable");
        };
        let first_line = error.into_diagnosis(&endpoint).to_string();
        assert!(
            first_line.contains(&format!("{}/memory/healthz", endpoint.url)),
            "{first_line}"
        );
    }

    /// Captures every event the probe emits on this thread, formatted.
    #[derive(Clone, Default)]
    struct CapturedLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for CapturedLog {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl CapturedLog {
        fn install(&self) -> tracing::subscriber::DefaultGuard {
            let writer = self.clone();
            tracing::subscriber::set_default(
                tracing_subscriber::fmt()
                    .with_max_level(tracing::Level::DEBUG)
                    .with_ansi(false)
                    .with_writer(move || writer.clone())
                    .finish(),
            )
        }

        /// The captured lines about the health probe only; reqwest and hyper
        /// log their own debug events too.
        fn probe_lines(&self) -> Vec<String> {
            String::from_utf8(self.0.lock().unwrap().clone())
                .unwrap()
                .lines()
                .filter(|line| line.contains("server health probe"))
                .map(str::to_owned)
                .collect()
        }
    }

    fn elapsed_ms_field(line: &str) -> u64 {
        let value = line
            .split("elapsed_ms=")
            .nth(1)
            .unwrap_or_else(|| panic!("no elapsed_ms field: {line}"));
        value
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap()
            .parse()
            .unwrap()
    }

    /// #3336: a refused or closed connection logs a warn line with the
    /// probed URL, its cause and the elapsed time. Credentials in the server
    /// URL never reach the log.
    #[tokio::test]
    async fn failed_probe_logs_a_warning_with_url_cause_and_elapsed_time() {
        let origin = ai_memory_test_support::dead_http_endpoint();
        let endpoint = ServerEndpoint::from_pair(
            Some(origin.replace("http://", "http://probe-user:probe-secret@") + "/memory"),
            Some("probe-bearer".into()),
        );
        let log = CapturedLog::default();
        let guard = log.install();
        let probe = probe_server(&endpoint).await;
        drop(guard);

        assert!(matches!(probe, ServerProbe::Unreachable(_)));
        let lines = log.probe_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        let line = &lines[0];
        assert!(line.contains("WARN"), "{line}");
        assert!(line.contains("server health probe failed"), "{line}");
        assert!(line.contains(&format!("{origin}/memory/healthz")), "{line}");
        assert!(line.contains("timed_out=false"), "{line}");
        assert!(line.contains("error="), "{line}");
        elapsed_ms_field(line);
        assert!(!line.contains("probe-secret"), "{line}");
        assert!(!line.contains("probe-user"), "{line}");
        assert!(!line.contains("probe-bearer"), "{line}");
    }

    /// #3336: a probe that waits out its timeout says so, with the wait.
    #[tokio::test]
    async fn timed_out_probe_logs_the_wait() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
        let log = CapturedLog::default();
        let guard = log.install();
        let probe = probe_server_with_timeout(&endpoint, Duration::from_millis(150)).await;
        drop(guard);

        assert!(matches!(probe, ServerProbe::Unreachable(_)));
        let lines = log.probe_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("WARN"), "{}", lines[0]);
        assert!(lines[0].contains("timed_out=true"), "{}", lines[0]);
        assert!(elapsed_ms_field(&lines[0]) >= 150, "{}", lines[0]);
    }

    /// #3336: an answered probe logs at debug only, with the status, so the
    /// default (info) log stays quiet on a healthy launch. The server URL's
    /// user information and the bearer stay out of the line.
    #[tokio::test]
    async fn answered_probe_logs_at_debug_with_status_and_elapsed_time() {
        let app = axum::Router::new().fallback(axum::routing::get(|| async { "ok" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = ServerEndpoint::from_pair(
            Some(format!("http://probe-user:probe-secret@{address}/memory")),
            Some("probe-bearer".into()),
        );
        let log = CapturedLog::default();
        let guard = log.install();
        let probe = probe_server(&endpoint).await;
        drop(guard);
        server.abort();

        assert!(matches!(probe, ServerProbe::Reachable));
        let lines = log.probe_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("DEBUG"), "{}", lines[0]);
        assert!(
            lines[0].contains("server health probe answered"),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("status=200"), "{}", lines[0]);
        assert!(
            lines[0].contains(&format!("http://{address}/memory/healthz")),
            "{}",
            lines[0]
        );
        elapsed_ms_field(&lines[0]);
        for credential in ["probe-user", "probe-secret", "probe-bearer"] {
            assert!(!lines[0].contains(credential), "{}", lines[0]);
        }
    }

    /// A caller polling for a server to come up expects failures; they stay
    /// at debug so the wait does not print a warning every 200 ms.
    #[tokio::test]
    async fn polling_probe_logs_failures_at_debug() {
        let endpoint = no_answer_endpoint();
        let log = CapturedLog::default();
        let guard = log.install();
        let probe = probe_server_quietly(&endpoint).await;
        drop(guard);

        assert!(matches!(probe, ServerProbe::Unreachable(_)));
        let lines = log.probe_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("DEBUG"), "{}", lines[0]);
        assert!(!lines[0].contains("WARN"), "{}", lines[0]);
    }

    /// A loopback server whose first `stall` connections are accepted and
    /// never answered; every later one gets a bare `404` (any HTTP answer
    /// means reachable). Returns the address and the connection count.
    async fn stall_then_answer(
        stall: usize,
    ) -> (
        std::net::SocketAddr,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::atomic::Ordering;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let connections = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = std::sync::Arc::clone(&connections);
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((mut stream, _)) = listener.accept().await {
                if seen.fetch_add(1, Ordering::SeqCst) < stall {
                    held.push(stream);
                    continue;
                }
                tokio::spawn(async move {
                    let mut request = [0_u8; 1024];
                    let _ = stream.read(&mut request).await;
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                        )
                        .await;
                });
            }
        });
        (address, connections)
    }

    /// #3347: a launch probe that stalls is tried again after 100 ms, and the
    /// first HTTP answer ends the loop: no further probe is sent.
    #[tokio::test]
    async fn launch_probe_retries_a_stalled_attempt_and_stops_on_an_answer() {
        use std::sync::atomic::Ordering;

        let (address, connections) = stall_then_answer(1).await;
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
        let started = Instant::now();
        let probe = probe_launch_server(&endpoint, Duration::from_millis(150), 2).await;
        assert!(matches!(probe, ServerProbe::Reachable));
        assert_eq!(
            connections.load(Ordering::SeqCst),
            2,
            "one retry, then stop"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(250),
            "the retry waits 100 ms after the 150 ms deadline: {:?}",
            started.elapsed()
        );
    }

    /// #3347: retries default to none, so the same stall is unreachable after
    /// a single attempt.
    #[tokio::test]
    async fn launch_probe_without_retries_sends_one_attempt() {
        use std::sync::atomic::Ordering;

        let (address, connections) = stall_then_answer(1).await;
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
        let probe = probe_launch_server(&endpoint, Duration::from_millis(150), 0).await;
        assert!(matches!(probe, ServerProbe::Unreachable(_)));
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }

    /// #3347: a server that never answers is given every retry, with the
    /// 100 ms and 200 ms waits, and the last attempt's error is returned.
    /// Only that final failure logs at warn.
    #[tokio::test]
    async fn launch_probe_exhausts_its_retries_and_warns_once() {
        use std::sync::atomic::Ordering;

        let (address, connections) = stall_then_answer(usize::MAX).await;
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);
        let log = CapturedLog::default();
        let guard = log.install();
        let started = Instant::now();
        let probe = probe_launch_server(&endpoint, Duration::from_millis(100), 2).await;
        let elapsed = started.elapsed();
        drop(guard);

        let ServerProbe::Unreachable(error) = probe else {
            panic!("a server that never answers stays unreachable");
        };
        assert!(error.error().is_timeout(), "{error:?}");
        assert_eq!(connections.load(Ordering::SeqCst), 3);
        assert!(
            elapsed >= Duration::from_millis(3 * 100 + 100 + 200),
            "three deadlines plus both waits: {elapsed:?}"
        );
        let lines = log.probe_lines();
        let level = |level: &str| lines.iter().filter(|line| line.contains(level)).count();
        assert_eq!(level("WARN"), 1, "{lines:?}");
        assert_eq!(level("DEBUG"), 2, "{lines:?}");
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.contains("INFO") && line.contains("retrying"))
                .count(),
            2,
            "{lines:?}"
        );
    }

    /// #3338: the launch probe waits as long as the deadline it is given, so
    /// a server that answers in 300 ms is unreachable at 100 ms and reachable
    /// at 1 s.
    #[tokio::test]
    async fn launch_probe_uses_the_deadline_it_is_given() {
        let app = axum::Router::new().fallback(axum::routing::get(|| async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            "ok"
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);

        assert!(matches!(
            probe_launch_server(&endpoint, Duration::from_millis(100), 0).await,
            ServerProbe::Unreachable(_)
        ));
        assert!(matches!(
            probe_launch_server(&endpoint, Duration::from_secs(1), 0).await,
            ServerProbe::Reachable
        ));
        server.abort();
    }

    /// The configured retry bound and the wait table agree, so every
    /// accepted retry has its own wait.
    #[test]
    fn every_accepted_retry_has_a_wait() {
        assert_eq!(
            LAUNCH_PROBE_RETRY_DELAYS.len(),
            usize::try_from(crate::config::MAX_LAUNCH_PROBE_RETRIES).unwrap()
        );
        assert_eq!(
            LAUNCH_PROBE_RETRY_DELAYS,
            [Duration::from_millis(100), Duration::from_millis(200)]
        );
    }

    /// The no-answer detection must recognize every platform's wording of
    /// "nothing answered": the typed io kinds, and the free-text variants
    /// hyper buries below reqwest on each OS. windows-latest says
    /// "operation timed out (os error 10060)" where Linux says
    /// "Connection refused (os error 111)".
    #[test]
    fn no_answer_detection_covers_refused_and_timeout_wording() {
        #[derive(Debug)]
        struct Wrapped(&'static str);
        impl std::fmt::Display for Wrapped {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.0)
            }
        }
        impl std::error::Error for Wrapped {}

        assert!(error_chain_indicates_no_answer(&std::io::Error::from(
            std::io::ErrorKind::ConnectionRefused
        )));
        assert!(error_chain_indicates_no_answer(&std::io::Error::from(
            std::io::ErrorKind::TimedOut
        )));
        assert!(error_chain_indicates_no_answer(&Wrapped(
            "error sending request for url (http://127.0.0.1:49374/healthz): operation timed \
             out (os error 10060)"
        )));
        assert!(error_chain_indicates_no_answer(&Wrapped(
            "error sending request for url (http://127.0.0.1:49374/healthz): Connection refused \
             (os error 111)"
        )));
        // Unrelated transport failures keep the generic HTTP-failure
        // message: a decode error answered, it did not go unanswered.
        assert!(!error_chain_indicates_no_answer(&Wrapped(
            "error decoding response body"
        )));
    }

    /// A server that answers 404 for `/healthz` (older than the route) is
    /// still reachable: presence, not health, is what the probe decides.
    #[tokio::test]
    async fn probe_reports_any_http_answer_as_reachable() {
        for status in [
            axum::http::StatusCode::OK,
            axum::http::StatusCode::NOT_FOUND,
            axum::http::StatusCode::METHOD_NOT_ALLOWED,
        ] {
            let app =
                axum::Router::new().fallback(axum::routing::get(move || async move { status }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);

            assert!(matches!(
                probe_server(&endpoint).await,
                ServerProbe::Reachable
            ));

            server.abort();
        }
    }

    /// A listener that accepts but never answers must be given up on within
    /// the probe timeout, not a TCP or default-client timeout.
    #[tokio::test]
    async fn probe_gives_up_within_its_own_timeout() {
        async fn accept_and_hold() -> std::net::SocketAddr {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move {
                // Accept connections, hold them open, and answer nothing —
                // the streams must outlive the accept so the client's only
                // way out is its own timeout.
                let mut held = Vec::new();
                while let Ok((stream, _)) = listener.accept().await {
                    held.push(stream);
                }
            });
            address
        }
        let address = accept_and_hold().await;
        let endpoint = ServerEndpoint::from_pair(Some(format!("http://{address}")), None);

        let started = Instant::now();
        assert!(matches!(
            probe_server_with_timeout(&endpoint, Duration::from_millis(150)).await,
            ServerProbe::Unreachable(_)
        ));
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(150), "gave up too early");
        assert!(
            elapsed < Duration::from_secs(2),
            "the probe timeout, not a transport default, bounds the wait ({elapsed:?})"
        );
    }

    /// The production probe stays bounded by design: a homelab down for
    /// maintenance must be classified in ~2s, never by an OS TCP timeout.
    #[test]
    fn probe_timeout_is_bounded_to_about_two_seconds() {
        assert!(PROBE_TIMEOUT <= Duration::from_secs(2));
        assert!(!PROBE_TIMEOUT.is_zero());
    }

    /// A checkout whose marker selects a server profile, the profile
    /// registered with a token, and an install whose own server and bearer
    /// are something else (#2016).
    struct ProfiledCheckout {
        _tmp: tempfile::TempDir,
        home: std::path::PathBuf,
        repo: std::path::PathBuf,
        data_dir: std::path::PathBuf,
    }

    impl ProfiledCheckout {
        fn new(marker: &str) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let repo = home.join("work").join("team-b").join("repo");
            let data_dir = home.join("data");
            std::fs::create_dir_all(&repo).unwrap();
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::write(repo.join(".ai-memory.toml"), marker).unwrap();
            let name = crate::server_profiles::ProfileName::parse("team-b").unwrap();
            crate::server_profiles::add(
                &data_dir,
                &name,
                "https://b.example/memory",
                &[home
                    .join("work")
                    .join("team-b")
                    .to_string_lossy()
                    .into_owned()],
                Some("PROFILE-TOKEN"),
            )
            .unwrap();
            Self {
                _tmp: tmp,
                home,
                repo,
                data_dir,
            }
        }

        fn config_in(&self, cwd: &Path, server_url: Option<&str>, ignore_marker: bool) -> Config {
            let mut config = Config {
                data_dir: self.data_dir.clone(),
                server_url: server_url.unwrap_or("https://install.example").to_owned(),
                runtime_env: crate::config::RuntimeEnv::for_checkout_tests(
                    cwd.to_string_lossy(),
                    self.home.to_string_lossy(),
                    server_url,
                    ignore_marker,
                ),
                ..Config::default()
            };
            config.auth.bearer_token = Some("INSTALL-TOKEN".to_owned());
            config
        }

        fn config(&self, server_url: Option<&str>, ignore_marker: bool) -> Config {
            self.config_in(&self.repo, server_url, ignore_marker)
        }
    }

    /// The marker's profile decides the server and the bearer, the same way
    /// the hook routes capture from this directory; the install's own bearer
    /// never travels to the profile's server.
    #[tokio::test]
    async fn a_checkout_command_uses_the_marker_profile_like_the_hook() {
        let checkout = ProfiledCheckout::new("server = \"team-b\"\n");
        let config = checkout.config(None, false);
        let hook = crate::server_profiles::route_for_cwd(
            &checkout.data_dir,
            &checkout.repo.to_string_lossy(),
            Some(&checkout.home),
        );
        assert_eq!(hook.resolution(), "marker");

        let ep = ServerEndpoint::for_checkout(&config).await.unwrap();
        assert_eq!(ep.url, "https://b.example");
        assert_eq!(ep.base_path, "/memory");
        assert_eq!(ep.auth_token.as_deref(), Some("PROFILE-TOKEN"));

        // A subdirectory inherits the routing.
        let nested = checkout.repo.join("src");
        std::fs::create_dir_all(&nested).unwrap();
        let ep = ServerEndpoint::for_checkout(&checkout.config_in(&nested, None, false))
            .await
            .unwrap();
        assert_eq!(ep.auth_token.as_deref(), Some("PROFILE-TOKEN"));
    }

    /// `AI_MEMORY_SERVER_URL` outranks the marker, and
    /// `AI_MEMORY_IGNORE_MARKER` skips it; both keep the install's bearer.
    /// Without a `server` key the command keeps its config.
    #[tokio::test]
    async fn explicit_env_and_unrouted_checkouts_keep_the_config_server() {
        let checkout = ProfiledCheckout::new("server = \"team-b\"\n");
        let ep = ServerEndpoint::for_checkout(&checkout.config(Some("https://env.example"), false))
            .await
            .unwrap();
        assert_eq!(ep.url, "https://env.example");
        assert_eq!(ep.auth_token.as_deref(), Some("INSTALL-TOKEN"));

        let ep = ServerEndpoint::for_checkout(&checkout.config(None, true))
            .await
            .unwrap();
        assert_eq!(ep.url, "https://install.example");
        assert_eq!(ep.auth_token.as_deref(), Some("INSTALL-TOKEN"));

        let unrouted = ProfiledCheckout::new("workspace = \"team-b\"\n");
        let ep = ServerEndpoint::for_checkout(&unrouted.config(None, false))
            .await
            .unwrap();
        assert_eq!(ep.url, "https://install.example");
        assert_eq!(ep.auth_token.as_deref(), Some("INSTALL-TOKEN"));
    }

    /// A selection the hook would refuse fails the command closed; it never
    /// falls back to the install's server with this checkout's request.
    #[tokio::test]
    async fn a_refused_marker_profile_fails_closed() {
        for (marker, reason) in [
            ("server = \"nobody\"\n", "rejected-unknown-profile"),
            ("server = \"../x\"\n", "rejected-invalid-profile-name"),
        ] {
            let checkout = ProfiledCheckout::new(marker);
            let error = ServerEndpoint::for_checkout(&checkout.config(None, false))
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(reason), "{error}");
            assert!(!error.contains("install.example"), "{error}");
            assert!(!error.contains("TOKEN"), "{error}");
        }

        // The profile's roots do not admit a checkout outside them.
        let checkout = ProfiledCheckout::new("server = \"team-b\"\n");
        let outside = checkout.home.join("work").join("team-c");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join(".ai-memory.toml"), "server = \"team-b\"\n").unwrap();
        let error = ServerEndpoint::for_checkout(&checkout.config_in(&outside, None, false))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("rejected-outside-roots"), "{error}");

        // A profile without a stored token is refused too.
        let checkout = ProfiledCheckout::new("server = \"team-b\"\n");
        std::fs::remove_file(checkout.data_dir.join("auth-tokens").join("team-b")).unwrap();
        let error = ServerEndpoint::for_checkout(&checkout.config(None, false))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("rejected-no-token"), "{error}");
    }

    #[tokio::test]
    async fn explicit_target_keeps_profile_refusals_and_explicit_overrides() {
        let checkout = ProfiledCheckout::new("server = \"team-b\"\n");
        // The ambient directory and Docker identity point elsewhere. They
        // still govern ordinary checkout commands, never an explicit target.
        let config = checkout.config_in(&checkout.home, None, false);
        let ambient = ServerEndpoint::for_checkout(&config).await.unwrap();
        assert_eq!(ambient.url, "https://install.example");
        let selected = ServerEndpoint::for_checkout_at(&config, &checkout.repo)
            .await
            .unwrap();
        assert_eq!(selected.url, "https://b.example");
        assert_eq!(selected.base_path, "/memory");
        assert_eq!(selected.auth_token.as_deref(), Some("PROFILE-TOKEN"));

        let outside = checkout.home.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join(".ai-memory.toml"), "server = \"team-b\"\n").unwrap();
        let refused = ServerEndpoint::for_checkout_at(&config, &outside)
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("rejected-outside-roots"));
        for (url, ignore_marker, expected) in [
            (
                Some("https://override.example"),
                false,
                "https://override.example",
            ),
            (None, true, "https://install.example"),
        ] {
            let config = checkout.config_in(&checkout.home, url, ignore_marker);
            let endpoint = ServerEndpoint::for_checkout_at(&config, &outside)
                .await
                .unwrap();
            assert_eq!(endpoint.url, expected);
            assert_eq!(endpoint.auth_token.as_deref(), Some("INSTALL-TOKEN"));
        }
        std::fs::remove_file(checkout.data_dir.join("auth-tokens/team-b")).unwrap();
        let refused = ServerEndpoint::for_checkout_at(&config, &checkout.repo)
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("rejected-no-token"));
    }

    #[tokio::test]
    async fn from_config_resolving_auth_uses_stored_oidc_for_authorization_header() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = Config {
            data_dir: tmp.path().to_path_buf(),
            ..Config::default()
        };
        config.auth.bearer_token = None;
        ai_memory_llm::OidcToken {
            access: secrecy::SecretString::from("oidc-access".to_string()),
            refresh: secrecy::SecretString::from("refresh-token".to_string()),
            expires_at_ms: u64::MAX,
            extra: ai_memory_llm::OidcExtras {
                issuer: "https://issuer.example.com/realms/team".to_string(),
                client_id: "ai-memory-cli".to_string(),
                token_endpoint: "https://issuer.example.com/token".to_string(),
            },
        }
        .save(&config.oidc_device_token_path())
        .expect("save test OIDC token");

        let ep = ServerEndpoint::from_config_resolving_auth(&config).await;
        let client = reqwest::Client::new();
        let req = ep
            .authenticate(client.get("http://localhost"))
            .build()
            .unwrap();
        let auth = req
            .headers()
            .get("authorization")
            .expect("Authorization header must be set")
            .to_str()
            .unwrap();

        assert_eq!(auth, "Bearer oidc-access");
    }

    // ----------------------------------------------------------------
    // Redirect refusal (parity with hook_capture::build_client)
    // ----------------------------------------------------------------

    async fn redirect_server(status: &'static str, target_url: &str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let target = target_url.to_owned();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 1024];
            let _ = stream.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 {status}\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(response.as_bytes()).await;
        });
        format!("http://{addr}")
    }

    /// An origin that answers `200` with HTML if anyone connects, so a test
    /// that accidentally follows the redirect fails closed instead of hanging.
    async fn login_origin() -> (String, Arc<AtomicBool>) {
        let contacted = Arc::new(AtomicBool::new(false));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/login", listener.local_addr().unwrap());
        let flag = Arc::clone(&contacted);
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                flag.store(true, Ordering::SeqCst);
                let mut buf = [0_u8; 1024];
                let _ = stream.read(&mut buf).await;
                let body = "<html>login</html>";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        (url, contacted)
    }

    #[tokio::test]
    async fn http_client_refuses_redirects() {
        let (target_url, contacted) = login_origin().await;
        let source_url = redirect_server("307 Temporary Redirect", &target_url).await;

        let response = http_client().get(&source_url).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::TEMPORARY_REDIRECT);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !contacted.load(Ordering::SeqCst),
            "redirect target must never be contacted"
        );
    }

    #[tokio::test]
    async fn get_json_does_not_follow_redirect() {
        let (target_url, contacted) = login_origin().await;
        let source_url = redirect_server("302 Found", &target_url).await;
        let endpoint = ServerEndpoint::from_pair(Some(source_url), None);
        let err = get_json::<serde_json::Value>(&endpoint, "/admin/status", &[])
            .await
            .unwrap_err();
        assert!(
            err.downcast_ref::<ServerResponseError>()
                .is_some_and(|error| error.status() == reqwest::StatusCode::FOUND),
            "302 must fail closed, got: {err:#}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !contacted.load(Ordering::SeqCst),
            "redirect target must never be contacted"
        );
    }

    #[tokio::test]
    async fn post_json_no_content_does_not_follow_redirect() {
        let (target_url, contacted) = login_origin().await;
        let source_url = redirect_server("307 Temporary Redirect", &target_url).await;
        let endpoint = ServerEndpoint::from_pair(Some(source_url), None);
        let err = post_json_no_content(&endpoint, "/admin/write-page", &())
            .await
            .unwrap_err();
        assert!(
            err.downcast_ref::<ServerResponseError>()
                .is_some_and(|error| error.status() == reqwest::StatusCode::TEMPORARY_REDIRECT),
            "307 must fail closed, got: {err:#}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !contacted.load(Ordering::SeqCst),
            "redirect target must never be contacted"
        );
    }

    #[tokio::test]
    async fn post_to_file_does_not_follow_a_redirect_or_write_the_target_body() {
        let (target_url, contacted) = login_origin().await;
        let source_url = redirect_server("302 Found", &target_url).await;
        let endpoint = ServerEndpoint::from_pair(Some(source_url), None);
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("backup.tar.gz");
        std::fs::write(&dest, b"previous usable archive").unwrap();
        let err = post_to_file(&endpoint, "/admin/backup", &dest)
            .await
            .unwrap_err();
        assert!(
            err.downcast_ref::<ServerResponseError>()
                .is_some_and(|error| error.status() == reqwest::StatusCode::FOUND),
            "302 must fail closed, got: {err:#}"
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous usable archive");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !contacted.load(Ordering::SeqCst),
            "redirect target must never be contacted"
        );
    }

    /// Serves one `200` response carrying `body` verbatim with a matching
    /// `Content-Length`, so a test controls the exact bytes a complete,
    /// successful download delivers.
    async fn archive_server(body: Vec<u8>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0_u8; 1024];
                let _ = stream.read(&mut buf).await;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            }
        });
        format!("http://{addr}")
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        use std::io::Write as _;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    /// A complete `200` whose gzip body is valid is persisted, replacing a
    /// previous archive — the control the corruption cases are measured against.
    #[tokio::test]
    async fn post_to_file_persists_a_valid_gzip_archive() {
        let good = gzip(b"wiki/example.md\nhello\n");
        let url = archive_server(good.clone()).await;
        let endpoint = ServerEndpoint::from_pair(Some(url), None);
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("saved.tar.gz");
        std::fs::write(&dest, b"previous usable archive").unwrap();

        let written = post_to_file(&endpoint, "/admin/backup", &dest)
            .await
            .unwrap();
        assert_eq!(written, good.len() as u64);
        assert_eq!(std::fs::read(&dest).unwrap(), good);
    }

    /// A complete `200` whose gzip body has a flipped CRC byte is rejected and
    /// the previous archive is left in place (#2206). The signature check alone
    /// would have replaced it with bytes `restore` then refuses.
    #[tokio::test]
    async fn post_to_file_rejects_a_corrupt_gzip_and_keeps_the_previous_archive() {
        let mut bad = gzip(b"wiki/example.md\nhello\n");
        let crc_byte = bad.len() - 8;
        bad[crc_byte] ^= 1;
        let url = archive_server(bad).await;
        let endpoint = ServerEndpoint::from_pair(Some(url), None);
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("saved.tar.gz");
        std::fs::write(&dest, b"previous usable archive").unwrap();

        let err = post_to_file(&endpoint, "/admin/backup", &dest)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("gzip"),
            "corrupt download must name a gzip failure, got: {err:#}"
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous usable archive");
    }

    /// A complete `200` whose gzip body is missing its 8-byte trailer is
    /// rejected and the previous archive survives (#2206).
    #[tokio::test]
    async fn post_to_file_rejects_a_truncated_gzip_trailer_and_keeps_the_previous_archive() {
        let full = gzip(b"wiki/example.md\nhello\n");
        let truncated = full[..full.len() - 8].to_vec();
        let url = archive_server(truncated).await;
        let endpoint = ServerEndpoint::from_pair(Some(url), None);
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("saved.tar.gz");
        std::fs::write(&dest, b"previous usable archive").unwrap();

        let err = post_to_file(&endpoint, "/admin/backup", &dest)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("gzip"),
            "truncated download must name a gzip failure, got: {err:#}"
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous usable archive");
    }
}
