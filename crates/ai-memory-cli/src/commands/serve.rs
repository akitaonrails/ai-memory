//! `ai-memory serve` — MCP server with optional filesystem watcher.

use std::future::{Future, IntoFuture};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ai_memory_consolidate::{
    AutoImproveReviewConfig, Consolidator, EmbedBackfillOptions, ObservationRetention,
    ScheduledAutoImproveSettings, SessionPageConsolidation, run_auto_improve_scheduler_tick_until,
    run_embedding_backfill, run_lint,
};
use ai_memory_core::{ActiveProject, IdentityKey, ProjectId, Sanitizer, WorkspaceId};
use ai_memory_hooks::{
    CLIENT_MARKER_HEADER, DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT, HookState, ProjectCacheStore,
    WorkstreamState, hook_router, workstream_router,
};
use ai_memory_llm::{
    Embedder, EmbeddingCapacity, LlmProvider, LlmProviders, LlmWorkload, ProviderAuth,
    ProviderChoice, ProviderHealth, local_capacity,
};
use ai_memory_mcp::human_auth::{Cidr, HumanAuthRuntime, LoginLimiter};
use ai_memory_mcp::oauth::{
    ClientOrigin, Issuer, OAuthSettings, OAuthState, SignInMethods, engine_router, token_router,
    well_known_router,
};
use ai_memory_mcp::{
    AdminState, AiMemoryServer, ScopeInvalidation, expire_legacy_cookie_mw, internal_auth_router,
    public_auth_router, require_dual_auth, session_auth_router,
};
use ai_memory_store::{
    ReaderPool, Store, TokenPepper, WriterHandle, hash_session_secret, hash_token,
};
use ai_memory_web::{
    HtmlAuthRedirectConfig, WebMountSpec, html_auth_redirect_mw, normalize_prefix,
    split_web_routers_with_metrics, web_base_href,
};
use ai_memory_wiki::{WatcherHandle, Wiki, WikiError, WikiResult, migrations, run_wiki_migrations};
use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rmcp::ServiceExt;
use rmcp::transport::stdio;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use secrecy::ExposeSecret;
use tokio_util::sync::CancellationToken;
use tracing::info;

use super::eval_embedding_cache::{EvalEmbeddingCache, eval_embedding_cache_dir};
use crate::cli::{ServeArgs, TransportKind};
use crate::config::{
    AuthSettings, AutoImproveSettings, Config, MaintenanceSettings, RerankerBackend,
};
use ai_memory_mcp::auth::{AuthState, require_bearer, require_mcp_bearer};

mod consolidation_cooldown;
use consolidation_cooldown::{ConsolidationCooldown, route_fingerprint};

/// 10 MB cap on inbound HTTP bodies. The /hook ingress accepts the
/// agent's raw payload which can include a tool output excerpt
/// (capped at 2 KB on our side via `truncate_excerpt`), but Claude
/// Code et al. send the full envelope, which can run to a few KB.
/// 10 MB is generous headroom; without a cap, axum streams unbounded
/// bodies into memory (audit critical #2).
const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;

/// `POST /admin/bootstrap` may carry a large JSON array of sources even
/// after client-side prune; keep hooks/MCP at [`MAX_BODY_BYTES`].
const BOOTSTRAP_MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
/// Startup and failure retry delay, capped by each job's configured interval.
const MAINTENANCE_STARTUP_DELAY_CAP: Duration = Duration::from_secs(60);
/// How often the durable SessionEnd consolidation worker checks for work when
/// no hook notification arrives (including jobs recovered after restart).
const SESSION_CONSOLIDATION_POLL_INTERVAL: Duration = Duration::from_secs(15);
/// How long after an outage pause a session handed back without a charge is due
/// again, so that every other due session is claimed first.
const OUTAGE_DEFER_MARGIN: Duration = Duration::from_secs(1);
/// A claimed job may be recovered after this long without completion. Provider
/// requests are expected to finish well inside this lease.
const SESSION_CONSOLIDATION_LEASE: Duration = Duration::from_secs(10 * 60);

/// Lock file guarding a data dir against a second `ai-memory serve` (#563).
const SERVE_LOCK_FILE: &str = ".serve.lock";

/// How long a wait on the shutdown path may run before the drain it is
/// waiting for is abandoned. axum's graceful shutdown waits for every
/// in-flight connection and a stateful or SSE MCP client can hold one open
/// indefinitely, so an unbounded drain is indistinguishable from ignoring the
/// signal: `docker stop` and `systemctl stop` would still burn their own
/// grace period and finish with SIGKILL (#699). Each wait is bounded on its
/// own, so a stop can take a small multiple of this.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// The signals that stop a running server, listened for on both transports.
///
/// Installed before the transport starts. The server runs as PID 1 under
/// `docker run` (no init shim), and for PID 1 the kernel discards any signal
/// whose handler is not installed — so a SIGTERM arriving during a slow boot
/// (the pre-migration archive, wiki migrations) must already have a listener
/// waiting for it. A tokio `Signal` queues a signal received before the first
/// `recv`, so registering early loses nothing (#699).
struct ShutdownSignals {
    #[cfg(unix)]
    interrupt: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    terminate: Option<tokio::signal::unix::Signal>,
}

impl ShutdownSignals {
    /// Install the listeners.
    ///
    /// A listener that cannot be registered degrades to the remaining one with
    /// a warning: losing one way to stop the server is bad, refusing to start
    /// over it is worse.
    #[cfg(unix)]
    fn install() -> Self {
        use tokio::signal::unix::{SignalKind, signal};

        fn listen(kind: SignalKind, name: &str) -> Option<tokio::signal::unix::Signal> {
            match signal(kind) {
                Ok(stream) => Some(stream),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        signal = name,
                        "cannot listen for this shutdown signal; the server will not stop on it"
                    );
                    None
                }
            }
        }

        Self {
            interrupt: listen(SignalKind::interrupt(), "SIGINT"),
            terminate: listen(SignalKind::terminate(), "SIGTERM"),
        }
    }

    /// Install the listeners. Non-unix has only ctrl-c.
    #[cfg(not(unix))]
    fn install() -> Self {
        Self {}
    }

    /// Resolve with the name of the first shutdown signal to arrive.
    #[cfg(unix)]
    async fn recv(&mut self) -> &'static str {
        match (self.interrupt.as_mut(), self.terminate.as_mut()) {
            (Some(interrupt), Some(terminate)) => tokio::select! {
                _ = interrupt.recv() => "SIGINT",
                _ = terminate.recv() => "SIGTERM",
            },
            (Some(interrupt), None) => {
                interrupt.recv().await;
                "SIGINT"
            }
            (None, Some(terminate)) => {
                terminate.recv().await;
                "SIGTERM"
            }
            // Both registrations failed: there is nothing left to wait for.
            (None, None) => std::future::pending().await,
        }
    }

    /// Resolve with the name of the first shutdown signal to arrive.
    #[cfg(not(unix))]
    async fn recv(&mut self) -> &'static str {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::warn!(%error, "ctrl-c listener failed; the server will not stop on it");
            std::future::pending::<()>().await;
        }
        "ctrl-c"
    }
}

/// The single-instance guard for `ai-memory serve`: an exclusive `flock` on
/// `<data-dir>/.serve.lock` held for the process lifetime. The OS releases it
/// when the process exits, so a crashed server never locks the operator out of
/// their own data.
#[derive(Debug)]
struct ServeLock {
    _file: std::fs::File,
}

/// Unlocked sidecar naming the lock holder (`pid=<n>`). Separate from the
/// lock file because Windows' exclusive lock blocks reads of the locked
/// file from other handles; informational only, rewritten by each holder.
fn holder_info_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(".serve.lock.holder")
}

/// Take the single-instance serve lock for `data_dir`.
///
/// A contended lock refuses startup naming the holder, unless `force` is set:
/// the operator who knows the previous server is gone (a hung holder, or a
/// mount with unreliable locking) must not be stranded. A filesystem that
/// cannot lock at all only downgrades the guard to a warning — refusing to
/// start there would be worse than the unguarded risk.
/// Transient failures `open`/`try_lock_exclusive` can raise on a healthy but
/// loaded machine: fd exhaustion (EMFILE per-process, ENFILE system-wide) and
/// interrupted syscalls (EINTR). These deserve a short retry. A `WouldBlock`
/// (another server already holds the lock, classified by
/// `is_drain_lock_busy_error`) is deliberately excluded — that is the correct
/// "someone else owns it" refusal and must surface immediately, never retried.
fn is_transient_serve_lock_error(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::Interrupted {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        // EMFILE (per-process fd limit) / ENFILE (system-wide fd limit).
        const EMFILE: i32 = 24;
        const ENFILE: i32 = 23;
        if code == EMFILE || code == ENFILE {
            return true;
        }
    }
    false
}

fn acquire_serve_lock(data_dir: &Path, force: bool) -> Result<Option<ServeLock>> {
    std::fs::create_dir_all(data_dir)
        .with_context(|| format!("creating data directory {}", data_dir.display()))?;
    let path = data_dir.join(SERVE_LOCK_FILE);
    use fs2::FileExt as _;

    // Open the file and take the exclusive flock under a short bounded retry
    // for transient errors only. A loaded machine (parallel test runs, an fd
    // storm) can bounce `open` with EMFILE/ENFILE or interrupt the lock call
    // with EINTR; a real server must not hard-fail on that. Mirrors
    // `acquire_drain_lock`'s bounded ~25ms backoff. A `WouldBlock` (another
    // holder) is never retried here — it falls through to the refusal path.
    const SERVE_LOCK_ACQUIRE_ATTEMPTS: u32 = 5;
    const SERVE_LOCK_ACQUIRE_BACKOFF: Duration = Duration::from_millis(25);
    let mut attempt: u32 = 0;
    let (file, lock_result) = loop {
        attempt += 1;
        let retriable = attempt < SERVE_LOCK_ACQUIRE_ATTEMPTS;
        let file = match std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(err) if retriable && is_transient_serve_lock_error(&err) => {
                std::thread::sleep(SERVE_LOCK_ACQUIRE_BACKOFF);
                continue;
            }
            Err(err) => {
                return Err(err).with_context(|| format!("opening serve lock {}", path.display()));
            }
        };
        match file.try_lock_exclusive() {
            Err(err) if retriable && is_transient_serve_lock_error(&err) => {
                std::thread::sleep(SERVE_LOCK_ACQUIRE_BACKOFF);
                continue;
            }
            result => break (file, result),
        }
    };

    match lock_result {
        Ok(()) => {
            // Informational only: the flock is the guard, and this names the
            // holder in a later refusal message. Best-effort, and written to
            // an UNLOCKED sidecar — on Windows the exclusive lock blocks
            // other handles from reading the locked file itself, which made
            // every refusal report "holder unknown".
            let _ = std::fs::write(
                holder_info_path(data_dir),
                format!("pid={}\n", std::process::id()),
            );
            tracing::info!(lock = %path.display(), "single-instance serve lock held");
            Ok(Some(ServeLock { _file: file }))
        }
        Err(err) if crate::commands::hook_spool::is_drain_lock_busy_error(&err) => {
            let holder = std::fs::read_to_string(holder_info_path(data_dir))
                .map(|text| text.trim().to_string())
                .unwrap_or_default();
            if force {
                tracing::warn!(
                    lock = %path.display(),
                    holder = %holder,
                    "another process holds the serve lock; continuing unguarded per --force"
                );
                return Ok(None);
            }
            anyhow::bail!(
                "another ai-memory serve process appears to be using {} ({}); two servers on one data directory corrupt wiki and index state — stop the other process, or pass --force if you are certain it is gone",
                data_dir.display(),
                if holder.is_empty() {
                    "holder unknown".to_owned()
                } else {
                    holder
                },
            )
        }
        Err(err) => {
            tracing::warn!(
                lock = %path.display(),
                error = %err,
                "cannot lock the data directory; running without the single-instance guard"
            );
            Ok(None)
        }
    }
}

fn validate_api_credential_pepper(api_credentials_exist: bool, auth: &AuthSettings) -> Result<()> {
    let pepper_present = auth
        .token_pepper
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty());
    if api_credentials_exist && !pepper_present {
        anyhow::bail!(
            "api credentials exist but [auth].token_pepper is missing or blank; restore the original pepper from configuration backup before serving"
        );
    }
    Ok(())
}

/// Bind native API-key hashes to the pepper that produced them.
///
/// The Argon2id verifier travels with SQLite backups without storing the
/// pepper. A different pepper is safe to bind while no credentials exist;
/// once hashes exist, a mismatch means the restored database and config do
/// not belong together and serving would silently reject every key.
async fn validate_api_credential_pepper_binding(
    store: &Store,
    api_credentials_exist: bool,
    auth: &AuthSettings,
) -> Result<()> {
    validate_api_credential_pepper(api_credentials_exist, auth)?;
    let Some(pepper) = auth
        .token_pepper
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    else {
        return Ok(());
    };

    if let Some(verifier) = store.reader.api_credential_pepper_verifier().await? {
        let matches = ai_memory_store::password::verify_password(pepper.to_owned(), verifier)
            .await
            .context("verifying the configured API credential pepper")?;
        if matches {
            return Ok(());
        }
        if api_credentials_exist {
            anyhow::bail!(
                "[auth].token_pepper does not match the pepper that hashed the restored API \
                 credentials; restore the original external config or token_pepper before \
                 serving (ai-memory backup does not archive config files outside the data dir)"
            );
        }
    }

    let verifier = ai_memory_store::password::hash_password(pepper.to_owned())
        .await
        .context("binding the configured API credential pepper")?;
    let bound = store
        .writer
        .bind_api_credential_pepper_verifier(verifier)
        .await?;
    if !bound {
        anyhow::bail!(
            "API credentials were added while binding [auth].token_pepper; restart so the \
             server can verify the final credential state"
        );
    }
    Ok(())
}

/// Validate the credentials that keep an existing multi-user installation
/// closed. Bootstrap installs have no user rows yet and retain their historical
/// compatibility behavior regardless of placeholder auth values.
fn validate_existing_users_auth(
    users_exist: bool,
    api_credentials_exist: bool,
    human_mode: bool,
    auth: &AuthSettings,
) -> Result<()> {
    validate_api_credential_pepper(api_credentials_exist, auth)?;
    let pepper_present = auth
        .token_pepper
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty());
    let bearer_present = auth
        .bearer_token
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty());
    if users_exist && !human_mode {
        return match (pepper_present, bearer_present) {
            (true, true) => Ok(()),
            (false, false) => anyhow::bail!(
                "users exist but [auth].token_pepper and [auth].bearer_token are missing or blank; restore both original secrets from configuration backup before serving"
            ),
            (false, true) => anyhow::bail!(
                "users exist but [auth].token_pepper is missing or blank; restore the original pepper from configuration backup before serving"
            ),
            (true, false) => anyhow::bail!(
                "users exist but [auth].bearer_token is missing or blank; configure the original static root bearer token before serving"
            ),
        };
    }
    Ok(())
}

fn secret_configured(secret: Option<&secrecy::SecretString>) -> bool {
    secret.is_some_and(|s| !s.expose_secret().trim().is_empty())
}

fn parse_trusted_proxy_cidrs(auth: &AuthSettings) -> Result<Vec<Cidr>> {
    auth.trusted_proxy_cidrs
        .iter()
        .map(|spec| {
            Cidr::parse(spec).map_err(|e| {
                anyhow::anyhow!("invalid [auth].trusted_proxy_cidrs entry {spec:?}: {e}")
            })
        })
        .collect()
}

async fn maybe_bootstrap_root(store: &Store, auth: &AuthSettings) -> Result<()> {
    if store.reader.bootstrap_completed().await? {
        if secret_configured(auth.initial_root_password.as_ref()) {
            tracing::warn!(
                "[auth].initial_root_password is ignored because bootstrap already completed; unset AI_MEMORY_AUTH__INITIAL_ROOT_PASSWORD"
            );
        }
        return Ok(());
    }
    let Some(password) = auth
        .initial_root_password
        .as_ref()
        .map(|s| s.expose_secret().to_string())
        .filter(|s| !s.trim().is_empty())
    else {
        return Ok(());
    };
    let username = auth
        .root_username
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("root");
    let recovery = auth
        .recovery_token
        .as_ref()
        .map(ExposeSecret::expose_secret)
        .filter(|s| !s.trim().is_empty());
    let reserved: Vec<&str> = [
        auth.bearer_token
            .as_deref()
            .filter(|s| !s.trim().is_empty()),
        auth.actor_proxy_bearer_token
            .as_deref()
            .filter(|s| !s.trim().is_empty()),
        recovery,
    ]
    .into_iter()
    .flatten()
    .collect();
    ai_memory_core::validate_human_password(&password, Some(username), &reserved)
        .context("initial root password does not meet policy")?;
    if let Some(pepper) = auth
        .token_pepper
        .as_deref()
        .filter(|p| !p.trim().is_empty())
    {
        let hash = hash_token(&password, &TokenPepper::new(pepper.to_string()));
        if store.reader.token_hash_exists(hash).await? {
            anyhow::bail!(
                "[auth].initial_root_password collides with an existing API credential; choose a different password"
            );
        }
    }
    let phc = ai_memory_store::password::hash_password(password)
        .await
        .context("hashing initial root password")?;
    store
        .writer
        .bootstrap_root(
            username.to_string(),
            auth.root_name.clone(),
            auth.root_email.clone(),
            phc,
        )
        .await
        .context("bootstrapping root user")?;
    tracing::warn!(
        "root user bootstrapped; unset AI_MEMORY_AUTH__INITIAL_ROOT_PASSWORD so the plaintext is not kept in the process environment"
    );
    Ok(())
}

async fn validate_configured_secret_collisions(
    store: &Store,
    auth: &AuthSettings,
    include_initial_password: bool,
) -> Result<()> {
    let Some(pepper) = auth
        .token_pepper
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(|value| TokenPepper::new(value.to_string()))
    else {
        return Ok(());
    };
    let mut secrets = Vec::new();
    if let Some(value) = auth
        .bearer_token
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        secrets.push(("[auth].bearer_token", value));
    }
    if let Some(value) = auth
        .actor_proxy_bearer_token
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        secrets.push(("[auth].actor_proxy_bearer_token", value));
    }
    if let Some(value) = auth
        .recovery_token
        .as_ref()
        .map(ExposeSecret::expose_secret)
        .filter(|value| !value.trim().is_empty())
    {
        secrets.push(("[auth].recovery_token", value));
    }
    if include_initial_password
        && let Some(value) = auth
            .initial_root_password
            .as_ref()
            .map(ExposeSecret::expose_secret)
            .filter(|value| !value.trim().is_empty())
    {
        secrets.push(("[auth].initial_root_password", value));
    }
    for (name, value) in secrets {
        if store
            .reader
            .token_hash_exists(hash_token(value, &pepper))
            .await?
        {
            anyhow::bail!(
                "{name} collides with an existing API credential; configure a distinct secret"
            );
        }
    }
    Ok(())
}

fn human_auth_intended(auth: &AuthSettings, bootstrap_completed: bool, any_password: bool) -> bool {
    bootstrap_completed
        || any_password
        || secret_configured(auth.initial_root_password.as_ref())
        || secret_configured(auth.recovery_token.as_ref())
}

fn require_recoverable_root_or_recovery(
    human_mode: bool,
    recoverable_roots: i64,
    recovery_configured: bool,
) -> Result<()> {
    if human_mode && recoverable_roots == 0 && !recovery_configured {
        anyhow::bail!(
            "human authentication is enabled but no recoverable root user exists; set [auth].recovery_token to rebuild root via POST /auth/recovery"
        );
    }
    Ok(())
}

fn reserved_human_passwords(auth: &AuthSettings) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(v) = auth
        .bearer_token
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        out.push(v.to_string());
    }
    if let Some(v) = auth
        .actor_proxy_bearer_token
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        out.push(v.to_string());
    }
    out
}

fn configured(value: Option<&String>) -> bool {
    value.is_some_and(|v| !v.trim().is_empty())
}

/// What the bound address tells us about network exposure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HttpExposure {
    /// Loopback-only, or authenticated. Nothing to warn about.
    Safe,
    /// Unauthenticated on a non-loopback address, allowed because the
    /// operator passed `--allow-insecure-no-auth`.
    InsecureByOverride,
    /// Human passwords and cookies are crossing a non-loopback plain-HTTP
    /// connection because the operator accepted that transport risk.
    InsecureHumanAuthByOverride,
    /// Unauthenticated on a non-loopback address inside a container, where
    /// the bind address is not evidence either way. See
    /// [`validate_http_exposure`].
    UndeterminedInContainer,
}

/// Detect that this process is running inside a container.
///
/// `/.dockerenv` is created by Docker, `/run/.containerenv` by Podman. The
/// official image also sets `AI_MEMORY_IN_CONTAINER`, so the signal survives
/// runtimes that create neither file.
fn running_in_container() -> bool {
    if std::env::var("AI_MEMORY_IN_CONTAINER").is_ok_and(|v| !v.trim().is_empty()) {
        return true;
    }
    Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists()
}

/// Refuse accidental unauthenticated network exposure after the listener has
/// selected its actual local address (which may differ from the bind input).
///
/// The check reads the bind address as evidence of reachability. That
/// inference holds on a host, but **not** inside a container: publishing a
/// port with `-p` requires binding `0.0.0.0` inside the namespace, and
/// whether that port reaches the network is decided by the host-side publish
/// spec — `-p 127.0.0.1:49374:49374` versus `-p 0.0.0.0:49374:49374` — which
/// the process cannot observe. Refusing there is a false positive that took
/// down the documented Quick Start container (#407), so containers get a
/// loud warning instead.
///
/// Note this is deliberately not backstopped by the `Host` allowlist: that
/// allowlist defends against DNS rebinding, where a browser sets the header.
/// A client that can route to the port sets `Host` freely, so it is not an
/// access control and cannot substitute for a token here.
fn validate_http_exposure(
    local_addr: SocketAddr,
    auth_enabled: bool,
    human_mode: bool,
    secure_cookie: bool,
    allow_insecure_no_auth: bool,
    allow_insecure_human_auth: bool,
    containerized: bool,
) -> Result<HttpExposure> {
    if local_addr.ip().is_loopback() {
        return Ok(HttpExposure::Safe);
    }
    if human_mode && !secure_cookie {
        if auth_enabled && allow_insecure_human_auth {
            return Ok(HttpExposure::InsecureHumanAuthByOverride);
        }
        anyhow::bail!(
            "refusing human authentication on non-loopback plain HTTP address {local_addr}: \
             passwords and session cookies require [auth].secure_cookie=true behind a trusted \
             HTTPS reverse proxy. Non-Secure human cookies are allowed only on loopback unless \
             --allow-insecure-human-auth explicitly accepts plaintext transport."
        );
    }
    if auth_enabled {
        return Ok(HttpExposure::Safe);
    }
    if allow_insecure_no_auth {
        return Ok(HttpExposure::InsecureByOverride);
    }
    if containerized {
        return Ok(HttpExposure::UndeterminedInContainer);
    }

    anyhow::bail!(
        "refusing unauthenticated plain HTTP on non-loopback address {local_addr}: anyone on the network could access ai-memory. Configure AI_MEMORY_AUTH_TOKEN or bind to a loopback address. For intentional LAN use, pass --allow-insecure-no-auth explicitly and review TLS options in docs/https-via-proxy.md."
    );
}

/// The operator-facing banner for an exposure that is not [`HttpExposure::Safe`].
///
/// Returned as text rather than printed so a test can assert it, and printed at
/// the call site with `eprintln!` rather than only `tracing::warn!`: the tracing
/// stderr layer sits behind `EnvFilter`, so `RUST_LOG=error` — or
/// `log_level = "error"` in the config, which feeds the same filter — silences a
/// warning whose whole job is to say the server is reachable from the network
/// without a credential. A security notice a log level can switch off is not a
/// notice. The structured `tracing::warn!` stays for log collectors.
fn exposure_banner(exposure: HttpExposure, local_addr: SocketAddr) -> Option<String> {
    match exposure {
        HttpExposure::Safe => None,
        HttpExposure::InsecureByOverride => Some(format!(
            "WARNING: ai-memory is listening on {local_addr} with NO AUTHENTICATION because \
             --allow-insecure-no-auth was supplied. Anyone who can reach this address can call \
             destructive MCP tools."
        )),
        HttpExposure::InsecureHumanAuthByOverride => Some(format!(
            "WARNING: ai-memory is serving HUMAN AUTHENTICATION on plain HTTP at {local_addr} \
             because --allow-insecure-human-auth was supplied. Passwords, API credentials, \
             session cookies, and memory data are unencrypted; a network peer can steal or \
             modify them. Use this only on a network whose plaintext risk you explicitly accept."
        )),
        HttpExposure::UndeterminedInContainer => Some(format!(
            "WARNING: ai-memory is listening on {local_addr} with NO AUTHENTICATION. Inside a \
             container the bind address cannot show whether this port reaches the network - the \
             host publish spec decides. Published with `-p 127.0.0.1:49374:49374` you are fine; \
             published on 0.0.0.0 or a LAN address, anyone on the network can call destructive \
             MCP tools. Run `ai-memory generate-auth-token` and set AI_MEMORY_AUTH_TOKEN."
        )),
    }
}

/// A configured `[auth].bearer_token_file` that holds no token must stop the
/// server: starting without one would serve every route unauthenticated, the
/// opposite of what the key asks for.
fn refuse_a_missing_token_file(auth: &AuthSettings) -> Result<()> {
    if let Some(path) = auth.missing_token_file() {
        anyhow::bail!(
            "[auth].bearer_token_file names {}, which is missing or empty; refusing to serve \
             without the bearer token it should hold. Run `ai-memory auth enable` to create a \
             new one, or restore it from your separate secret backup (`ai-memory backup` \
             intentionally excludes auth token files).",
            path.display()
        );
    }
    Ok(())
}

/// Validate the trusted proxy's least-privilege credential and optional stable
/// root identity before binding the server.
fn validate_trusted_proxy_auth(auth: &AuthSettings) -> Result<()> {
    let proxy_enabled = configured(auth.actor_proxy_bearer_token.as_ref());
    if proxy_enabled && !configured(auth.bearer_token.as_ref()) {
        anyhow::bail!(
            "[auth].actor_proxy_bearer_token requires [auth].bearer_token so administration keeps a distinct root credential"
        );
    }
    if proxy_enabled
        && auth.actor_proxy_bearer_token.as_deref().map(str::trim)
            == auth.bearer_token.as_deref().map(str::trim)
    {
        anyhow::bail!(
            "[auth].actor_proxy_bearer_token must differ from [auth].bearer_token; sharing the root credential would let a missing proxy identity fall through as root"
        );
    }
    let root_issuer = configured(auth.root_issuer.as_ref());
    let root_subject = configured(auth.root_subject.as_ref());
    if root_issuer != root_subject {
        anyhow::bail!(
            "[auth].root_issuer and [auth].root_subject must be configured together because an OIDC subject is unique only within its issuer"
        );
    }
    Ok(())
}

/// The base path as configured, before [`normalize_prefix`]: the flag over
/// the config file.
fn raw_base_path<'a>(args: &'a ServeArgs, config: &'a Config) -> &'a str {
    args.base_path.as_deref().unwrap_or(&config.base_path)
}

/// `--enable-oauth` serves HTTP routes only.
fn refuse_oauth_without_http(args: &ServeArgs) -> Result<()> {
    if args.enable_oauth && !matches!(args.transport, TransportKind::Http) {
        anyhow::bail!("--enable-oauth requires --transport http");
    }
    Ok(())
}

/// The sign-in methods the OAuth page offers: a password needs human auth, a
/// key needs the pepper its hash was made with.
fn oauth_sign_in(auth: &AuthSettings, human_mode: bool) -> SignInMethods {
    SignInMethods {
        password: human_mode,
        api_key: configured(auth.token_pepper.as_ref()),
    }
}

/// Validate `[auth] oauth.*` for `serve --enable-oauth`.
///
/// `Ok(None)` without the flag, whatever the keys hold. With it, each refusal
/// names the key or setting to fix. `base_path` is compared after
/// normalization, so the issuer must name the prefix the server really
/// serves.
fn resolve_oauth_settings(
    args: &ServeArgs,
    auth: &AuthSettings,
    base_path: &str,
    allowed_hosts: &[String],
    auth_enabled: bool,
    sign_in: SignInMethods,
) -> Result<Option<OAuthSettings>> {
    if !args.enable_oauth {
        return Ok(None);
    }
    refuse_oauth_without_http(args)?;
    // Without authority `/mcp` admits every request as anonymous: it never
    // answers the 401 that starts a sign-in, and a token would grant nothing.
    if !auth_enabled {
        anyhow::bail!(
            "--enable-oauth requires authentication: configure a root bearer token or human password login"
        );
    }
    if !sign_in.password && !sign_in.api_key {
        anyhow::bail!(
            "--enable-oauth requires a sign-in method: configure human password login or [auth].token_pepper"
        );
    }
    let Some(value) = auth
        .oauth
        .issuer
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        anyhow::bail!("--enable-oauth requires [auth] oauth.issuer");
    };
    let issuer = Issuer::parse(value)
        .map_err(|reason| anyhow::anyhow!("invalid [auth] oauth.issuer {value}: {reason}"))?;
    // The metadata advertises endpoints under the issuer path and the
    // well-known routes are registered from it, so it must be the prefix the
    // server serves. Normalization also keeps out what axum cannot route
    // (`:x`, `*x` and braces panic in `Router::route`): such a base path is
    // never served, so an issuer naming it fails here, before any router.
    let base = normalize_prefix(base_path);
    if issuer.path() != base {
        let shown = |path: &str| {
            if path.is_empty() {
                "/".to_owned()
            } else {
                path.to_owned()
            }
        };
        let (path, base) = (shown(issuer.path()), shown(&base));
        anyhow::bail!("[auth] oauth.issuer path {path} must equal the base path {base}");
    }
    // The Host guard sees what a client using the issuer sends: the host and
    // any non-default port, which is the issuer origin without its scheme.
    let host = issuer
        .origin()
        .split_once("://")
        .map_or(issuer.host(), |(_, authority)| authority);
    if !allowed_hosts.is_empty() && !host_allowed(host, allowed_hosts) {
        anyhow::bail!("[auth] oauth.issuer host {host} is not in allowed_hosts");
    }
    if auth.oauth.client_origins.is_empty() {
        anyhow::bail!("--enable-oauth requires at least one [auth] oauth.client_origins entry");
    }
    let client_origins = auth
        .oauth
        .client_origins
        .iter()
        .map(|value| {
            ClientOrigin::parse(value).map_err(|reason| {
                anyhow::anyhow!("invalid [auth] oauth.client_origins entry {value}: {reason}")
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(OAuthSettings {
        issuer,
        client_origins,
    }))
}

/// [`resolve_oauth_settings`] with what `run` knows once human auth is decided.
fn oauth_settings_for(
    args: &ServeArgs,
    config: &Config,
    human_mode: bool,
) -> Result<Option<OAuthSettings>> {
    resolve_oauth_settings(
        args,
        &config.auth,
        raw_base_path(args, config),
        &config.allowed_hosts,
        // The rule `AuthState::enabled` applies once serving, with the same
        // filter on blank and placeholder tokens.
        AuthState::new(config.auth.bearer_token.clone()).enabled() || human_mode,
        oauth_sign_in(&config.auth, human_mode),
    )
}

/// Mount the bearer-only machine routes.
///
/// `/mcp` gets its own guard, `require_mcp_bearer`, the only middleware that
/// can accept an OAuth access token. Keeping it a separate layer on the `/mcp`
/// service, rather than a path check inside one shared guard, means no nest or
/// base path can widen where such a token works. Without OAuth configured the
/// two guards behave the same.
fn mount_machine_routes<S>(
    mcp_service: S,
    machine: axum::Router,
    reader: ai_memory_store::ReaderPool,
    auth: Arc<AuthState>,
) -> axum::Router
where
    S: tower::Service<Request<Body>, Error = std::convert::Infallible>
        + Clone
        + Send
        + Sync
        + 'static,
    S::Response: IntoResponse,
    S::Future: Send + 'static,
{
    let mcp = axum::Router::new()
        .nest_service("/mcp", mcp_service)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(axum::middleware::from_fn_with_state(
            auth.clone(),
            require_mcp_bearer,
        ));
    let trusted_proxy_identity = auth.actor_proxy_bearer().is_some();
    let rest = machine
        .merge(ai_memory_mcp::identity::router(
            reader.clone(),
            trusted_proxy_identity,
        ))
        .merge(ai_memory_mcp::open_sessions::router(
            ai_memory_mcp::open_sessions::OpenSessionsState {
                reader,
                trusted_proxy_identity,
            },
        ))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(axum::middleware::from_fn_with_state(auth, require_bearer));
    mcp.merge(rest)
}

/// Can a trusted proxy actually assert identities on this server?
///
/// The MCP admin gates read this to know that distinct operators are in play
/// even when a proxied deployment never writes a `users` row.
fn trusted_proxy_identity_enabled(auth: &AuthSettings) -> bool {
    configured(auth.actor_proxy_bearer_token.as_ref())
}

struct ConsolidatorSetup {
    server: AiMemoryServer,
    consolidator: Option<Arc<Consolidator>>,
    llm_providers: LlmProviders,
}

fn maintenance_start_delay(
    last_success_at: Option<i64>,
    now_microseconds: i64,
    interval: Duration,
) -> Duration {
    let fallback = interval.min(MAINTENANCE_STARTUP_DELAY_CAP);
    let Some(last_success_at) = last_success_at else {
        return fallback;
    };
    let interval_microseconds = i64::try_from(interval.as_micros()).unwrap_or(i64::MAX);
    let due_at = last_success_at.saturating_add(interval_microseconds);
    if due_at <= now_microseconds {
        fallback
    } else {
        // A future persisted timestamp (clock correction / restore) must not
        // defer maintenance longer than its configured interval.
        Duration::from_micros(due_at.saturating_sub(now_microseconds) as u64).min(interval)
    }
}

#[cfg(test)]
async fn run_persisted_maintenance_job<F, Fut, R, RFut, N>(
    writer: WriterHandle,
    job: ai_memory_store::MaintenanceJob,
    interval: Duration,
    load_last_success: R,
    now_microseconds: N,
    tick: F,
) where
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send,
    R: FnMut() -> RFut + Send + 'static,
    RFut: Future<Output = Result<Option<i64>>> + Send,
    N: Fn() -> i64 + Send + 'static,
{
    run_persisted_maintenance_job_with_cancel(
        writer,
        job,
        interval,
        CancellationToken::new(),
        load_last_success,
        now_microseconds,
        tick,
    )
    .await;
}

async fn run_persisted_maintenance_job_with_cancel<F, Fut, R, RFut, N>(
    writer: WriterHandle,
    job: ai_memory_store::MaintenanceJob,
    interval: Duration,
    cancel: CancellationToken,
    mut load_last_success: R,
    now_microseconds: N,
    mut tick: F,
) where
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send,
    R: FnMut() -> RFut + Send + 'static,
    RFut: Future<Output = Result<Option<i64>>> + Send,
    N: Fn() -> i64 + Send + 'static,
{
    let retry_delay = interval.min(MAINTENANCE_STARTUP_DELAY_CAP);
    let mut cadence_known = false;
    let mut delay = Duration::ZERO;

    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
        if !cadence_known {
            let loaded = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                res = load_last_success() => res,
            };
            match loaded {
                Ok(last_success_at) => {
                    delay = maintenance_start_delay(last_success_at, now_microseconds(), interval);
                    cadence_known = true;
                }
                Err(error) => {
                    if cancel.is_cancelled() {
                        return;
                    }
                    tracing::warn!(%error, job = job.as_str(), "maintenance cadence state read failed; retrying before running work");
                    delay = retry_delay;
                }
            }
            continue;
        }
        let tick_res = tick().await;
        if cancel.is_cancelled() {
            return;
        }
        match tick_res {
            Ok(()) => match writer.record_maintenance_job_success(job).await {
                Ok(()) => delay = interval,
                Err(error) => {
                    if cancel.is_cancelled() {
                        return;
                    }
                    tracing::warn!(%error, job = job.as_str(), "maintenance success state write failed; retrying job");
                    delay = retry_delay;
                }
            },
            Err(error) => {
                tracing::warn!(%error, job = job.as_str(), "scheduled maintenance job failed; retrying");
                delay = retry_delay;
            }
        }
    }
}

/// Maximum number of transport-failed (or slow-outage-backed-off) session
/// consolidation jobs passively requeued when a real LLM consolidation
/// succeeds.
const TRANSPORT_RECOVERY_REQUEUE_LIMIT: usize = 10;

fn session_consolidation_retry_delay(attempt: u32, transport_unreachable: bool) -> Duration {
    if transport_unreachable && attempt >= ai_memory_store::SESSION_CONSOLIDATION_MAX_ATTEMPTS {
        let slow_exponent = attempt
            .saturating_sub(ai_memory_store::SESSION_CONSOLIDATION_MAX_ATTEMPTS)
            .min(3);
        // Slow outage schedule past the fast attempts:
        // 30m -> 1h -> 2h -> 4h (capped at 4h through attempt 11).
        Duration::from_secs(1_800_u64.saturating_mul(1_u64 << slow_exponent))
    } else {
        let exponent = attempt.saturating_sub(1).min(4);
        Duration::from_secs(30_u64.saturating_mul(1_u64 << exponent))
    }
}

/// Whether a direct provider or the entire fallback chain is unreachable
/// at the HTTP transport layer.
fn is_transport_unreachable_session_consolidation_error(
    error: &ai_memory_consolidate::ConsolidatorError,
) -> bool {
    matches!(
        error,
        ai_memory_consolidate::ConsolidatorError::Llm(llm) if llm.is_transport_unreachable()
    )
}

/// Failures that must terminate a SessionEnd queue job: re-sending the same
/// expensive prompt cannot clear them.
///
/// An LLM failure defers to [`ai_memory_llm::LlmError::is_transient`], which
/// is the same predicate the two in-process consolidation retry loops already
/// gate on — `complete_structured_with_retry` in `ai-memory-consolidate`'s
/// `consolidator.rs` and the bootstrap chunk loop in its `bootstrap.rs`. One
/// definition of "worth another expensive call" then covers all three retry
/// sites: a provider `429` or `5xx` and an `Http` timeout/connect failure
/// never reached the model, so they keep the queue's bounded,
/// backoff-scheduled retry up to the attempt cap, while everything else — a
/// malformed (`Serde`) or unexpected (`UnexpectedShape`) structured response,
/// an output-budget stop (`TruncatedResponse`), empty content
/// (`EmptyContent`), a rejected or expired credential (`Auth`), a missing
/// provider configuration (`NotConfigured`), a schema failure (`Schema`), a
/// malformed-request `4xx` — reproduces on identical inputs, so the job goes
/// terminal and the heuristic page the SessionEnd hook already wrote remains.
/// Exhausted credit or quota pauses the queue until the route is eligible
/// again. A fallback chain exhausted solely by transport failures also
/// stays on the durable queue's backoff. A provider outage pauses the queue
/// before this classification applies.
///
/// A `ConsolidatorError::Serde` is not an `LlmError`: it is this crate's own
/// JSON failure on an unchanged input and stays terminal on its own.
fn is_terminal_session_consolidation_error(
    error: &ai_memory_consolidate::ConsolidatorError,
) -> bool {
    match error {
        // Exhausted credit or quota keeps the job pending until the route
        // cooldown allows another attempt.
        ai_memory_consolidate::ConsolidatorError::Llm(llm) => {
            !llm.is_transient() && !llm.is_quota_exhausted() && !llm.is_transport_unreachable()
        }
        ai_memory_consolidate::ConsolidatorError::Serde(_) => true,
        // Map-reduce validation is deterministic on unchanged input: a
        // second attempt re-sends the same expensive stages and fails the
        // same way. One queue attempt per execution.
        ai_memory_consolidate::ConsolidatorError::UngroundedExtractions(_)
        | ai_memory_consolidate::ConsolidatorError::IncompleteCoverage(_)
        | ai_memory_consolidate::ConsolidatorError::ChunkDoesNotFit => true,
        _ => false,
    }
}

/// Delay before the first profile pass, so it never competes with migration
/// and first-request work on boot.
const PROFILE_PASS_STARTUP_DELAY: Duration = Duration::from_secs(120);
/// Wait after a SessionEnd wake-up before the pass runs, so a burst of
/// session ends costs one pass.
const PROFILE_PASS_DEBOUNCE: Duration = Duration::from_secs(30);
/// Cadence of the profile pass when no session ends wake it.
const PROFILE_PASS_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// What the cross-project profile worker needs.
struct ProfileWorker {
    reader: ai_memory_store::ReaderPool,
    writer: WriterHandle,
    wiki: Wiki,
    llm: Option<Arc<dyn LlmProvider>>,
    settings: ai_memory_core::profile::ProfileSettings,
    trusted_proxy_identity: bool,
}

/// Harvest and converge the cross-project profile
/// (`docs/design-cross-project-profile.md`): once shortly after startup, then
/// after every SessionEnd (debounced) and hourly. Each pass reads only what is
/// new past the per-project marks. The deployment's operator topology is read
/// per pass, so adding the first database user turns an `auto` profile off
/// without a restart.
async fn run_profile_worker(
    worker: ProfileWorker,
    notify: Arc<tokio::sync::Notify>,
    cancel: CancellationToken,
) {
    tokio::select! {
        () = cancel.cancelled() => return,
        () = tokio::time::sleep(PROFILE_PASS_STARTUP_DELAY) => {},
    }
    loop {
        let distinguishes = match worker
            .reader
            .distinguishes_operators(worker.trusted_proxy_identity)
            .await
        {
            Ok(distinguishes) => distinguishes,
            Err(error) => {
                tracing::warn!(%error, "profile pass could not read the operator topology");
                true
            }
        };
        if worker.settings.effective_share(distinguishes).is_some() {
            let config = ai_memory_consolidate::profile::ProfilePassConfig {
                settings: worker.settings.clone(),
                distinguishes_operators: distinguishes,
            };
            let started = std::time::Instant::now();
            match ai_memory_consolidate::profile::run_profile_pass(
                &worker.reader,
                &worker.writer,
                &worker.wiki,
                worker.llm.as_ref(),
                &config,
            )
            .await
            {
                Ok(report) if report.candidates_added > 0 || report.entries_written > 0 => info!(
                    share = report.share,
                    projects = report.projects_harvested,
                    candidates = report.candidates_added,
                    written = report.entries_written,
                    skipped_manual = report.skipped_manual.len(),
                    llm_calls = report.llm_calls,
                    llm_fallbacks = report.llm_fallbacks,
                    errors = report.errors.len(),
                    elapsed_ms = started.elapsed().as_millis(),
                    "profile pass updated the cross-project profile"
                ),
                Ok(report) if !report.errors.is_empty() => tracing::warn!(
                    errors = ?report.errors,
                    "profile pass finished with errors"
                ),
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "profile pass failed"),
            }
        }
        tokio::select! {
            () = cancel.cancelled() => return,
            () = notify.notified() => {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(PROFILE_PASS_DEBOUNCE) => {},
                }
            }
            () = tokio::time::sleep(PROFILE_PASS_INTERVAL) => {},
        }
    }
}

async fn session_consolidation_actor(
    reader: &ReaderPool,
    session_id: ai_memory_core::SessionId,
) -> ai_memory_core::ActorContext {
    match reader.session_actor_user(session_id).await {
        Ok(Some(owner)) => IdentityKey::from_storage_key(&owner)
            .map(|key| key.to_actor_context())
            .unwrap_or_else(|| {
                tracing::warn!(
                    session = %session_id,
                    "session owner is not a valid identity key; consolidating as anonymous"
                );
                ai_memory_core::ActorContext::anonymous()
            }),
        Ok(None) => ai_memory_core::ActorContext::anonymous(),
        Err(error) => {
            tracing::warn!(
                %error,
                session = %session_id,
                "could not read session owner; consolidating as anonymous"
            );
            ai_memory_core::ActorContext::anonymous()
        }
    }
}

async fn run_session_consolidation_worker(
    writer: WriterHandle,
    reader: ReaderPool,
    consolidator: Arc<Consolidator>,
    mut billing_cooldown: ConsolidationCooldown,
    notify: Arc<tokio::sync::Notify>,
    cancel: CancellationToken,
    #[cfg(test)] completed: Arc<tokio::sync::Notify>,
) {
    let mut deferred_until: Option<tokio::time::Instant> = None;
    loop {
        let now = jiff::Timestamp::now().as_microsecond();
        if let Some(delay) = billing_cooldown.remaining(now) {
            // New arrivals stay pending, without spending a queue attempt.
            // Only an actual queued job can contact the provider at expiry.
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(delay) => {},
            }
            continue;
        }
        let lease_micros =
            i64::try_from(SESSION_CONSOLIDATION_LEASE.as_micros()).unwrap_or(i64::MAX);
        let job = match writer
            .claim_session_consolidation(now, now.saturating_sub(lease_micros))
            .await
        {
            Ok(job) => job,
            Err(error) => {
                tracing::warn!(%error, "session consolidation queue claim failed");
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = notify.notified() => {},
                    () = tokio::time::sleep(SESSION_CONSOLIDATION_POLL_INTERVAL) => {},
                }
                continue;
            }
        };

        let Some(mut job) = job else {
            let wait = deferred_until
                .and_then(|due| due.checked_duration_since(tokio::time::Instant::now()))
                .map_or(SESSION_CONSOLIDATION_POLL_INTERVAL, |due| {
                    due.min(SESSION_CONSOLIDATION_POLL_INTERVAL)
                });
            tokio::select! {
                () = cancel.cancelled() => return,
                () = notify.notified() => {},
                () = tokio::time::sleep(wait) => {},
            }
            continue;
        };

        let session_id = job.session_id();
        let generation = job.generation();
        let attempts = job.attempts();
        // The agent's own session page is kept, whether it was written while
        // the session was open or lands during the completion: the write is
        // conditional on the page version read before the check.
        let actor = session_consolidation_actor(&reader, session_id).await;
        let result = tokio::select! {
            () = cancel.cancelled() => {
                if let Err(error) = writer.release_session_consolidation(job).await {
                    tracing::warn!(%error, %session_id, generation, "failed to release session consolidation during shutdown");
                }
                return;
            }
            result = consolidator.consolidate_claimed_session(&mut job, actor) => result,
        };

        match result {
            Ok(consolidated) => match writer.complete_session_consolidation(job).await {
                Ok(()) => {
                    match consolidated {
                        SessionPageConsolidation::Consolidated(outcome) => {
                            billing_cooldown.clear(jiff::Timestamp::now().as_microsecond());
                            billing_cooldown.end_outage();
                            info!(
                                session = %session_id,
                                generation,
                                attempts,
                                path = %outcome.path,
                                "queued LLM consolidation written",
                            );
                            // A real provider call just succeeded: passively
                            // requeue a bounded batch of transport-failed or
                            // outage-backed-off jobs with zero active probing.
                            let requeue_now = jiff::Timestamp::now().as_microsecond();
                            match writer
                                .requeue_transport_failed_session_consolidations(
                                    requeue_now,
                                    TRANSPORT_RECOVERY_REQUEUE_LIMIT,
                                )
                                .await
                            {
                                Ok(requeued) if requeued > 0 => info!(
                                    requeued,
                                    "requeued transport-failed session consolidation jobs after provider recovery",
                                ),
                                Ok(_) => {}
                                Err(error) => tracing::warn!(
                                    %error,
                                    "failed to requeue transport-failed session consolidation jobs",
                                ),
                            }
                        }
                        SessionPageConsolidation::AgentPageKept => info!(
                            session = %session_id,
                            generation,
                            "session page was written by the agent; queued consolidation skipped",
                        ),
                    }
                    #[cfg(test)]
                    completed.notify_one();
                }
                Err(error) => tracing::warn!(
                    %error,
                    session = %session_id,
                    generation,
                    "session consolidation succeeded but queue completion failed",
                ),
            },
            Err(error) => {
                let now = jiff::Timestamp::now().as_microsecond();
                let billing_delays = match &error {
                    ai_memory_consolidate::ConsolidatorError::Llm(llm) => {
                        billing_cooldown.billing_delays(llm)
                    }
                    _ => None,
                };
                if let Some((delay, restart_delay)) = billing_delays {
                    // Persist the pause before settling the job. A crash in
                    // between leaves the existing expiring lease to recover.
                    billing_cooldown.pause(now, delay, restart_delay);
                    tracing::warn!(
                        cooldown_secs = delay.as_secs(),
                        "billing exhaustion paused queued session consolidation",
                    );
                    if matches!(
                        &error,
                        ai_memory_consolidate::ConsolidatorError::Llm(
                            ai_memory_llm::LlmError::FallbackQuotaExhausted { attempted: 0, .. }
                        )
                    ) {
                        // Another caller opened every circuit. This claim
                        // reached no provider, so release it without a retry charge.
                        if let Err(error) = writer.release_session_consolidation(job).await {
                            tracing::warn!(%error, %session_id, generation, "failed to release session consolidation skipped by open quota circuits");
                        }
                        continue;
                    }
                }
                let outage = match &error {
                    ai_memory_consolidate::ConsolidatorError::Llm(llm)
                        if billing_delays.is_none() =>
                    {
                        llm.provider_outage()
                    }
                    _ => None,
                };
                let outage = outage.and_then(|outage| {
                    let (delay, streak) = billing_cooldown.pause_for_outage(outage)?;
                    tracing::warn!(
                        pause_secs = delay.as_secs(),
                        streak,
                        error_summary = %ai_memory_consolidate::redacted_error_summary(&error),
                        "provider outage paused queued session consolidation",
                    );
                    Some((outage, delay, streak))
                });
                if let Some((outage, pause, streak)) = outage
                    && (outage.attempted == 0 || (outage.refused && streak > 1))
                {
                    // The outage already cost the queue one attempt, or this
                    // claim reached no provider. A call that some model may
                    // have received is always charged, so a session that makes
                    // the provider fail cannot retry forever. The refusal may
                    // still be about this session alone, so the others go first.
                    let defer = pause.saturating_add(OUTAGE_DEFER_MARGIN);
                    let until = i64::try_from(defer.as_micros()).unwrap_or(i64::MAX);
                    if let Err(error) = writer
                        .defer_session_consolidation(job, now.saturating_add(until))
                        .await
                    {
                        tracing::warn!(%error, %session_id, generation, "failed to release session consolidation during a provider outage");
                    }
                    deferred_until = tokio::time::Instant::now().checked_add(defer);
                    continue;
                }
                let terminal_error =
                    outage.is_none() && is_terminal_session_consolidation_error(&error);
                if terminal_error {
                    // A definitive failure is an answer: the outage is over.
                    billing_cooldown.end_outage();
                }
                let transport_unreachable =
                    is_transport_unreachable_session_consolidation_error(&error);
                let max_attempts = if transport_unreachable {
                    ai_memory_store::TRANSPORT_RECOVERY_MAX_ATTEMPTS
                } else {
                    ai_memory_store::SESSION_CONSOLIDATION_MAX_ATTEMPTS
                };
                let retry_at = if terminal_error || attempts >= max_attempts {
                    None
                } else if billing_delays.is_some() || outage.is_some() {
                    // Route-level pause controls when this job can run. A
                    // reconfigured route can begin draining it immediately.
                    Some(now)
                } else {
                    let delay = session_consolidation_retry_delay(attempts, transport_unreachable);
                    let delay_micros = i64::try_from(delay.as_micros()).unwrap_or(i64::MAX);
                    Some(now.saturating_add(delay_micros))
                };
                let terminal = retry_at.is_none();
                if let Err(store_error) = writer
                    .fail_session_consolidation(
                        job,
                        ai_memory_consolidate::redacted_error_summary(&error),
                        retry_at,
                    )
                    .await
                {
                    tracing::warn!(
                        error = %store_error,
                        session = %session_id,
                        generation,
                        "failed to persist session consolidation failure",
                    );
                } else if terminal {
                    tracing::error!(
                        error_summary = %ai_memory_consolidate::redacted_error_summary(&error),
                        session = %session_id,
                        generation,
                        attempts,
                        "queued LLM consolidation exhausted retries; heuristic page remains",
                    );
                } else {
                    tracing::warn!(
                        error_summary = %ai_memory_consolidate::redacted_error_summary(&error),
                        session = %session_id,
                        generation,
                        attempts,
                        "queued LLM consolidation failed; queued for retry",
                    );
                }
            }
        }
    }
}

/// Wraps [`tokio::net::TcpListener`] to enable TCP keepalive on every
/// accepted connection.
///
/// Without this, a hook client whose peer dies without sending FIN (laptop
/// sleep, a VPN/Tailscale flap, an abrupt kill) leaves its socket
/// `ESTABLISHED` forever: the OS default is keepalive off, so the fd is
/// never reclaimed. Over days that leaks one fd per dead peer until
/// `accept()` starts failing with `EMFILE` and the healthcheck breaks (#792).
/// Keepalive makes the kernel probe idle connections and close ones whose
/// peer no longer answers.
///
/// This is built on axum's own [`axum::serve::ListenerExt::tap_io`] rather
/// than a hand-rolled `impl axum::serve::Listener`. A hand-rolled newtype
/// was tried first: it compiles as a `Listener`, but
/// `into_make_service_with_connect_info::<SocketAddr>()` additionally needs
/// `SocketAddr: Connected<IncomingStream<'_, L>>`, and axum only ships that
/// impl for its own `TcpListener` and for `TapIo<L, F>` (generically, for any
/// `L: Listener`) — never for an arbitrary third-party `L`. Implementing
/// `Connected` ourselves is blocked by the orphan rule: neither `Connected`,
/// `SocketAddr`, nor `IncomingStream` (a plain, non-fundamental axum type) is
/// local to this crate. `tap_io` is the extension point axum actually
/// provides for exactly this "touch every accepted `Io`" case, and it keeps
/// `ConnectInfo` (real peer `SocketAddr`) working for free.
fn keepalive_listener(
    listener: tokio::net::TcpListener,
    keepalive_secs: u64,
) -> axum::serve::TapIo<
    tokio::net::TcpListener,
    impl FnMut(&mut tokio::net::TcpStream) + Send + 'static,
> {
    // `None` when `tcp_keepalive_secs = 0` (keepalive disabled) — pass
    // accepted sockets through unmodified.
    let keepalive = (keepalive_secs > 0).then(|| {
        let idle = Duration::from_secs(keepalive_secs);
        socket2::TcpKeepalive::new()
            .with_time(idle)
            .with_interval(idle)
    });
    axum::serve::ListenerExt::tap_io(listener, move |stream: &mut tokio::net::TcpStream| {
        let Some(keepalive) = keepalive.as_ref() else {
            return;
        };
        let sock_ref = socket2::SockRef::from(&*stream);
        if let Err(error) = sock_ref.set_tcp_keepalive(keepalive) {
            // Guard, don't panic (runtime paths never unwrap/expect): a
            // platform or socket-state quirk here should not take down the
            // connection, just leave it without the reaping this wrapper
            // exists to provide.
            tracing::warn!(%error, "failed to set TCP keepalive on accepted connection");
        }
    })
}

/// Print the boot warning to an operator-facing stream. The English text is
/// the catalog key: `diagnostic` translates it at the terminal boundary.
fn emit_migration_backup_warning<W: std::io::Write>(
    out: &mut W,
    i18n: &ai_memory_core::i18n::Localizer,
    status: &ai_memory_store::SchemaStatus,
) {
    let text = crate::localization::diagnostic(
        i18n,
        format!(
            "about to migrate the database schema without a new backup: this boot did not create a pre-migration package (current schema {current}, target schema {target}). Run `ai-memory backup` with the previous binary before upgrading to keep a restorable snapshot",
            current = status.current,
            target = status.target,
        ),
    );
    // An unwritable stderr must not stop a server boot over a warning.
    let _ = writeln!(out, "{text}");
}

/// Run the `serve` subcommand.
///
/// # Errors
/// Returns an error if the store cannot be opened, the watcher cannot
/// install, or the transport setup fails.
pub async fn run(config: &Config, args: ServeArgs) -> Result<()> {
    // Before anything slow: boot takes the pre-migration archive and runs the
    // wiki migrations, and a signal arriving in that window has to be caught
    // rather than fall through to the default disposition (#699).
    let mut shutdown = ShutdownSignals::install();

    validate_web_ui_args(args.enable_web, args.web_ui_dir.as_deref())?;
    #[cfg(feature = "management-ui")]
    if args.enable_management_ui && !matches!(args.transport, TransportKind::Http) {
        anyhow::bail!("--enable-management-ui requires --transport http");
    }

    #[cfg(feature = "management-ui")]
    if args.enable_management_ui && args.enable_web && normalize_prefix(&args.web_slug) == "/manage"
    {
        anyhow::bail!("the management console reserves /manage; choose a different --web-slug");
    }

    refuse_a_missing_token_file(&config.auth)?;
    if args.enable_session_management && !matches!(args.transport, TransportKind::Http) {
        anyhow::bail!("--enable-session-management requires --transport http");
    }
    if args.enable_self_service_keys && !matches!(args.transport, TransportKind::Http) {
        anyhow::bail!("--enable-self-service-keys requires --transport http");
    }
    refuse_oauth_without_http(&args)?;
    config.require_llm_fallback_credentials()?;

    // Merge config + CLI CORS origins (config first, CLI adds new entries).
    // Validation runs before binding so a misconfigured origin is caught early.
    let cors_origins = merge_cors_origins(&config.cors_allow_origins, &args.cors_allow_origin);
    validate_cors_origins(&cors_origins)?;

    // Guard the data dir before anything opens it: a second serve process
    // means a second writer actor, a second git handle on the wiki, and a
    // second active-project pointer (#563). Held until `run` returns.
    let serve_lock = acquire_serve_lock(&config.data_dir, args.force)?;

    // #633: take the pre-migration safety archive BEFORE `Store::open` advances
    // the SQLite schema, so the archive captures the true pre-2.0 state a 1.x
    // binary can reopen. `Store::open` below runs the DB migrations; if the
    // backup ran after it (as it used to, inside the wiki migration), the
    // archived `db/` would already be at the 2.x schema and the documented
    // rollback to 1.x would be impossible. A no-op for a fresh install or an
    // already-migrated store; the OKF wiki migration reuses this archive instead
    // of taking a second, post-DB-migration one.
    let backup_dest_override = std::env::var("AI_MEMORY_BACKUP_DIR")
        .ok()
        .map(std::path::PathBuf::from);
    let pre_migration_backup =
        migrations::snapshot_before_db_migration(&config.data_dir, backup_dest_override.as_deref())
            .with_context(|| "taking the pre-migration safety backup")?;

    // The pre-open snapshot only takes a package on the 1.x→2.0 path, so
    // every other schema migration (a 2.x→3.x upgrade of an already
    // conformant store, for instance) would otherwise run with no backup at
    // all. Warn when this boot is about to advance the schema without having
    // created a package this boot. `None` also covers a package an earlier
    // boot created and the receipt still points at: it may protect an older
    // version than the one this migration starts from, so the warning says
    // only that this boot made none. The version read is best-effort: a fresh
    // install (no database, or no applied history yet) never warns, and an
    // unreadable database must not block boot — `Store::open` below surfaces
    // the real error.
    if pre_migration_backup.is_none() {
        let schema_status = match ai_memory_store::schema_status(&config.data_dir) {
            Ok(status) => status,
            Err(error) => {
                tracing::debug!(
                    %error,
                    "could not read the database schema version; \
                     the pre-migration backup warning is skipped"
                );
                None
            }
        };
        if let Some(status) = schema_status
            && status.has_pending_migrations()
        {
            // A warning a log filter can silence is no warning at all: print
            // it to stderr, translated at the terminal boundary.
            emit_migration_backup_warning(&mut std::io::stderr(), &config.i18n, &status);
        }
    }

    let mut store = Store::open(&config.data_dir)
        .with_context(|| format!("opening store at {}", config.data_dir.display()))?;
    // Every reader handle below is cloned from this one, so the opt-in
    // ranking signals are set once, here, and inherited everywhere.
    store.reader.set_retrieval_tuning(config.retrieval.tuning());
    // Same reasoning for the FTS stopword list (issue #953): resolved once
    // from `[search.fts]` here, then shared by every cloned reader handle.
    store
        .reader
        .set_fts_stopwords(config.search.fts.stopwords());
    // Every writer handle is cloned from this one too (#3011).
    store
        .writer
        .set_inbox_capacity(config.messaging.inbox_capacity);
    // `[auth] new_projects_restricted` is a property of this server process,
    // not of its transport: set it before the workspace and project below are
    // created, and for both the HTTP and the default stdio transport. The
    // stdio arm used to leave the writer's default (`Open`) in place, so a
    // project created there landed open while an HTTP server on the same data
    // dir would have restricted it.
    store
        .writer
        .set_new_project_mode(if config.auth.new_projects_restricted {
            ai_memory_store::AccessMode::Restricted
        } else {
            ai_memory_store::AccessMode::Open
        })
        .await?;
    let store = store;

    // One-shot legacy heal (issue #103): NULL out any project repo_path that
    // is a prefix-match catch-all. That means the $HOME and filesystem-root
    // sentinels, plus any path that exists locally but is not a git work-tree
    // root, so existing broken installs self-correct on upgrade. Uses the same
    // $HOME source as the router's match-time guard (captured once in `Config`)
    // so heal and guard agree on its meaning.
    let healed = store
        .writer
        .heal_catch_all_repo_paths(config.home_dir.clone())
        .await?;
    if healed > 0 {
        tracing::info!(
            healed,
            "healed catch-all project repo_path rows ($HOME, filesystem root, or non-git-root path)"
        );
    }

    let api_credentials_exist = store.reader.api_credentials_exist().await?;
    validate_api_credential_pepper_binding(&store, api_credentials_exist, &config.auth).await?;
    let bootstrap_completed_before_start = store.reader.bootstrap_completed().await?;
    validate_configured_secret_collisions(&store, &config.auth, !bootstrap_completed_before_start)
        .await?;
    maybe_bootstrap_root(&store, &config.auth).await?;
    let bootstrap_completed = store.reader.bootstrap_completed().await?;
    let any_password = store.reader.any_password_hash().await?;
    let human_mode = human_auth_intended(&config.auth, bootstrap_completed, any_password);
    require_recoverable_root_or_recovery(
        human_mode,
        store.reader.count_recoverable_roots().await?,
        secret_configured(config.auth.recovery_token.as_ref()),
    )?;
    validate_existing_users_auth(
        store.reader.users_exist().await?,
        api_credentials_exist,
        human_mode,
        &config.auth,
    )?;
    validate_trusted_proxy_auth(&config.auth)?;
    let trusted_proxy_cidrs = parse_trusted_proxy_cidrs(&config.auth)?;
    let oauth = oauth_settings_for(&args, config, human_mode)?;

    // Run any outstanding wiki-structure migrations before the watcher starts
    // so file moves and renames are never raced by the reconciler.
    let wiki_root = config.data_dir.join("wiki");
    run_wiki_migrations(
        &store.writer,
        &store.reader,
        &wiki_root,
        &migrations::registry(),
    )
    .await
    .with_context(|| "applying wiki-structure migrations")?;

    let ws = store
        .writer
        .get_or_create_workspace(args.workspace.clone())
        .await?;
    let proj = store
        .writer
        .get_or_create_project(ws, args.project.clone(), None)
        .await?;
    // Build the privacy strip from config. Compile errors in
    // user-supplied regex abort startup with a clear message so
    // operators discover misconfiguration immediately.
    let sanitizer = Sanitizer::new(&config.sanitize)
        .context("compiling sanitizer.extra_patterns from config")?;
    let wiki = Wiki::new(&config.data_dir, store.writer.clone())?
        .with_sanitizer(sanitizer.clone())
        // Reader attached unconditionally: admission name-resolution uses it
        // when a chain is configured, and the startup scope-manifest backfill
        // (below) always needs it to enumerate scopes.
        .with_store_reader(store.reader.clone())
        // `[maintenance] reconcile_tombstones_deleted_pages` (#929), read once
        // by `Config::load` above and threaded through here — the one place
        // this flag is consulted outside `Config`, per invariant #1.
        .with_reconcile_tombstones_deleted_pages(
            config.maintenance.reconcile_tombstones_deleted_pages,
        );
    // Attach the admission webhook chain (operator-configured via
    // `[[admission_webhooks]]` in config.toml or `AI_MEMORY_ADMISSION_WEBHOOKS__N__*`
    // env vars). Empty config = no chain attached, zero overhead. The store
    // reader is forwarded so the chain can resolve workspace_id/project_id
    // into the human names webhooks address pages by.
    let wiki = if config.admission_webhooks.is_empty() {
        wiki
    } else {
        let chain = ai_memory_wiki::AdmissionChain::new(config.admission_webhooks.clone())
            .context("building admission webhook chain")?;
        tracing::info!(
            count = config.admission_webhooks.len(),
            "admission webhook chain attached"
        );
        wiki.with_admission_chain(chain)
    };
    let provider_health = ProviderHealth::default();
    let (wiki, embedder) = configure_embedder(config, &store, wiki, &provider_health).await?;
    ensure_local_reranker_fetched(config).await?;

    // Make the wiki tree self-describing: write each scope's `_meta.md`
    // (workspace/project name + repo_path) if missing, so the markdown alone
    // can rebuild the index via `ai-memory reindex`. Idempotent; non-fatal.
    match wiki.backfill_scope_manifests().await {
        Ok(0) => {}
        Ok(n) => tracing::info!(count = n, "wrote _meta.md scope manifests"),
        Err(e) => tracing::warn!(error = %e, "scope-manifest backfill failed (non-fatal)"),
    }
    // Older builds could copy a date or non-RFC 3339 time into `stale_after`
    // from `expires_at`. Repair exact copies in place.
    match wiki.repair_date_only_stale_after().await {
        Ok((0, 0)) => {}
        Ok((rows, files)) => tracing::info!(
            rows,
            files,
            "repaired copied OKF stale_after on existing pages"
        ),
        Err(e) => tracing::warn!(error = %e, "OKF stale_after repair failed (non-fatal)"),
    }
    let baseline_checkpoint = {
        let wiki = wiki.clone();
        tokio::task::spawn_blocking(move || wiki.ensure_upgrade_baseline_checkpoint())
            .await
            .map_err(|e| WikiError::Io(std::io::Error::other(e.to_string())))
            .and_then(|res| res)
    };
    match classify_baseline_checkpoint(&baseline_checkpoint) {
        BaselineCheckpointLog::Created => {
            if let Ok(Some(oid)) = &baseline_checkpoint {
                tracing::info!(checkpoint = %oid, "created wiki upgrade baseline checkpoint");
            }
        }
        BaselineCheckpointLog::Clean => {}
        // An owner-check failure is silent-but-fatal to the wiki git history:
        // capture keeps working, but no checkpoint is ever committed, so it
        // must not hide in a WARN. This is the Windows LocalSystem-service /
        // user-owned-data-dir case (docs/windows.md Scenario E).
        BaselineCheckpointLog::OwnerFailure => tracing::error!(
            error = %baseline_checkpoint.as_ref().err().map(ToString::to_string).unwrap_or_default(),
            "wiki git commits are failing libgit2's owner check: the wiki repository is not \
             owned by the account running ai-memory. Run the service AS THE OWNING USER (see \
             docs/windows.md Scenario E) — capture continues, but no wiki checkpoints will be \
             committed until this is fixed."
        ),
        BaselineCheckpointLog::OtherFailure => {
            if let Err(e) = &baseline_checkpoint {
                tracing::warn!(error = %e, "wiki upgrade baseline checkpoint failed (non-fatal)");
            }
        }
    }

    // Keep the guard alive until shutdown stops it before closing the store.
    let watcher = start_watcher(&args, &wiki)?;
    let cancel = CancellationToken::new();

    // Shared between the MCP server and the hook router: the hook
    // router publishes the cwd-resolved project on each event; the MCP
    // read tools read it as their default so a shared HTTP server
    // answers for the project the agent is actually in, not the static
    // `--project` (issue #2). In stdio mode no hook router is built, so
    // this stays empty and the baked-in default is used.
    // Construct ActiveProject with the configured `[auto_scope]` mode +
    // TTL/cap. `per_actor` (default) and `per_session` keyed-isolate
    // concurrent sessions / operators; `single` preserves the pre-v1.39
    // process-wide slot.
    let active_project = ActiveProject::with_config(
        config.auto_scope.mode,
        std::time::Duration::from_secs(config.auto_scope.session_ttl_secs),
        config.auto_scope.max_entries,
    );
    tracing::info!(
        mode = ?config.auto_scope.mode,
        session_ttl_secs = config.auto_scope.session_ttl_secs,
        max_entries = config.auto_scope.max_entries,
        "active-project isolation mode"
    );
    let decay_params = config.decay.decay_params();
    let mut server = AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, proj)
        .with_wiki(wiki.clone())
        .with_decay_params(decay_params)
        .with_decay_breadth_weight(config.decay.breadth_weight)
        .with_observation_retention(config.decay.observation_retention())
        .with_token_call_tool_retention_days(config.decay.token_call_tool_retention_days)
        .with_ledger_retention(config.decay.ledger_retention())
        .with_compact_cold_episodic(config.decay.compact_cold_episodic)
        .with_contradiction_band(config.contradiction_band_min, config.contradiction_band_max)
        .with_auto_improve_require_approval(config.auto_improve.require_approval)
        .with_auto_improve_require_approval_prefixes(
            config.auto_improve.require_approval_prefixes.clone(),
        )
        .with_auto_improve_review_config(auto_improve_review_config_from_settings(
            &config.auto_improve,
            config.consolidation.output_language.clone(),
            sanitizer.clone(),
        ))
        .with_active_project(active_project.clone())
        .with_sanitizer(sanitizer.clone())
        .with_trusted_proxy_identity(trusted_proxy_identity_enabled(&config.auth))
        .with_per_user_slots(config.slots.per_user)
        .with_profile(config.profile.clone())
        .with_answer_context_budget(config.query_answer.max_context_tokens)
        .with_default_limit(config.retrieval.default_result_limit)
        .with_default_min_relevance(config.retrieval.min_relevance)
        .with_retrieval_history_recording(
            config.retrieval.record_history,
            config.retrieval.history_retention_per_session,
        )
        .with_strip_root_combinators(config.strip_root_combinators)
        .with_gemini_safe_schemas(config.gemini_safe_schemas)
        .with_tool_profile(
            args.mcp_tool_profile
                .map_or(ai_memory_mcp::McpToolProfile::Full, Into::into),
        );
    if let Some(e) = embedder.clone() {
        server = server.with_embedder(e);
    }
    let consolidator_setup =
        configure_consolidator(config, server, &store, &wiki, ws, proj, &provider_health)?;
    let server = consolidator_setup.server;
    let consolidator = consolidator_setup.consolidator;
    let llm_providers = consolidator_setup.llm_providers;
    let profile_llm = llm_providers.get(LlmWorkload::Profile).cloned();
    // Share the tool router's last-activity clock with the B3 dream scheduler so
    // it can tell an idle box from a busy one and cancel a run on the operator's
    // return.
    let activity_clock = server.activity_clock();
    let mut maintenance_tasks = start_maintenance_scheduler(
        config.maintenance.clone(),
        config.auto_improve.clone(),
        store.reader.clone(),
        store.writer.clone(),
        wiki.clone(),
        embedder.clone(),
        llm_providers.clone(),
        config.decay,
        config.sessions,
        config.dream,
        activity_clock,
        config.contradiction_band_min,
        config.contradiction_band_max,
        config.consolidate_on_session_end,
        consolidator.is_some(),
        config.consolidation.output_language.clone(),
        serve_lock.is_some(),
        cancel.child_token(),
    )
    .await;
    // One-time repair of link rows an older link scanner recorded (#3041).
    // Not maintenance: it runs whatever `[maintenance]` says, in the
    // background so startup never waits on a large wiki, one writer
    // transaction per batch so live writes interleave. Joined and cancelled
    // with the maintenance jobs at shutdown; a pass cut short records
    // nothing and runs again at the next start.
    maintenance_tasks.push(spawn_link_index_repair(wiki.clone(), cancel.child_token()));

    match args.transport {
        TransportKind::Stdio => {
            let mut watcher = watcher;
            info!("MCP server ready on stdio (Ctrl-C to stop)");
            // `serve` resolves only once a client has completed the MCP
            // `initialize` handshake, so the signal races the handshake as
            // well as the session that follows it: a Ctrl-C before any client
            // connected is the exact state a launched-but-unused server sits
            // in, and until #699 nothing here listened for one at all.
            let service = tokio::select! {
                // A handshake that completes in the same poll a signal
                // arrives in counts as connected: an unbiased select would
                // pick either branch at random.
                biased;
                service = server.serve(stdio()) => Some(service?),
                signal = shutdown.recv() => {
                    info!(signal, "shutdown signal received before a client connected; stopping");
                    cancel.cancel();
                    if let Some(w) = watcher.as_mut() {
                        w.signal_stop();
                    }
                    None
                }
            };
            if let Some(service) = service {
                // Take the token before `waiting` consumes the service:
                // stopping the transport is the only way out of that await.
                let stop = service.cancellation_token();
                let mut waiting = std::pin::pin!(service.waiting());
                let signal = tokio::select! {
                    result = &mut waiting => {
                        result?;
                        None
                    }
                    signal = shutdown.recv() => Some(signal),
                };
                if let Some(signal) = signal {
                    info!(
                        signal,
                        "shutdown signal received; stopping the stdio transport"
                    );
                    cancel.cancel();
                    if let Some(w) = watcher.as_mut() {
                        w.signal_stop();
                    }
                    stop.cancel();
                    // A signal is a normal stop, so nothing below turns it
                    // into a failing exit — but neither does it wait forever.
                    match tokio::time::timeout(SHUTDOWN_GRACE, waiting).await {
                        Ok(Ok(_)) => {}
                        Ok(Err(error)) => {
                            tracing::warn!(%error, "stdio transport ended abnormally during shutdown");
                        }
                        Err(_) => tracing::warn!(
                            grace_secs = SHUTDOWN_GRACE.as_secs(),
                            "stdio transport did not stop within the shutdown grace period; exiting anyway"
                        ),
                    }
                }
            }
            stop_background_tasks_and_close_store(
                &cancel,
                watcher,
                maintenance_tasks,
                None,
                None,
                &store,
            )
            .await;
        }
        TransportKind::Http => {
            seed_active_project_fallback(&store.reader, &active_project).await;
            let bind = args.bind.clone().unwrap_or_else(|| config.bind.clone());
            let watcher_cell = Arc::new(tokio::sync::Mutex::new(watcher));
            let profile_notify = Arc::new(tokio::sync::Notify::new());
            let profile_task = tokio::spawn(run_profile_worker(
                ProfileWorker {
                    reader: store.reader.clone(),
                    writer: store.writer.clone(),
                    wiki: wiki.clone(),
                    llm: profile_llm.clone(),
                    settings: config.profile.clone(),
                    trusted_proxy_identity: trusted_proxy_identity_enabled(&config.auth),
                },
                profile_notify.clone(),
                cancel.child_token(),
            ));
            let (session_consolidation_notify, session_consolidation_task) =
                if let Some(consolidator) = consolidator.clone() {
                    let notify = Arc::new(tokio::sync::Notify::new());
                    let billing_cooldown = ConsolidationCooldown::open(
                        &config.data_dir,
                        route_fingerprint(config)?,
                        Duration::from_secs(config.llm_quota_cooldown_secs),
                        &config.consolidation,
                    );
                    let task = tokio::spawn(run_session_consolidation_worker(
                        store.writer.clone(),
                        store.reader.clone(),
                        consolidator,
                        billing_cooldown,
                        notify.clone(),
                        cancel.child_token(),
                        #[cfg(test)]
                        Arc::new(tokio::sync::Notify::new()),
                    ));
                    info!(
                        max_attempts = ai_memory_store::SESSION_CONSOLIDATION_MAX_ATTEMPTS,
                        "durable session consolidation worker started"
                    );
                    (Some(notify), Some(task))
                } else {
                    (None, None)
                };
            let HttpApp {
                router,
                auth_enabled,
            } = build_http_app(HttpSurface {
                config,
                args: &args,
                store: &store,
                wiki: &wiki,
                server: &server,
                cancel: &cancel,
                ws,
                proj,
                sanitizer: &sanitizer,
                active_project: &active_project,
                consolidator: consolidator.clone(),
                llm_providers,
                embedder: embedder.clone(),
                provider_health: &provider_health,
                session_consolidation_notify,
                profile_notify,
                bind: &bind,
                human_mode,
                trusted_proxy_cidrs: &trusted_proxy_cidrs,
                cors_origins: &cors_origins,
                oauth,
            })
            .await?;
            let listener = tokio::net::TcpListener::bind(&bind)
                .await
                .with_context(|| format!("binding {bind}"))?;
            let local_addr = listener
                .local_addr()
                .context("reading bound HTTP listener address")?;
            let exposure = validate_http_exposure(
                local_addr,
                auth_enabled,
                human_mode,
                config.auth.secure_cookie,
                args.allow_insecure_no_auth,
                args.allow_insecure_human_auth,
                running_in_container(),
            )?;
            info!(
                %local_addr,
                auth = auth_enabled,
                body_limit_mb = MAX_BODY_BYTES / 1024 / 1024,
                "MCP HTTP server ready (POST /mcp, POST /hook, Ctrl-C to stop)",
            );
            // Unconditional: see `exposure_banner` for why this does not ride
            // on the tracing filter.
            if let Some(banner) = exposure_banner(exposure, local_addr) {
                eprintln!("{banner}");
            }
            if exposure == HttpExposure::InsecureByOverride {
                tracing::warn!(
                    %local_addr,
                    "starting unauthenticated plain HTTP on a non-loopback address because \
                     --allow-insecure-no-auth was supplied — anyone on the network can call \
                     destructive MCP tools"
                );
            } else if exposure == HttpExposure::InsecureHumanAuthByOverride {
                tracing::warn!(
                    %local_addr,
                    "starting human authentication on non-loopback plain HTTP because \
                     --allow-insecure-human-auth was supplied — passwords, API credentials, \
                     session cookies, and memory data cross the network unencrypted"
                );
            } else if exposure == HttpExposure::UndeterminedInContainer {
                tracing::warn!(
                    %local_addr,
                    "no AI_MEMORY_AUTH_TOKEN configured. Inside a container the bind address \
                     cannot show whether this port reaches the network — that is decided by \
                     the host publish spec. If you published it with `-p 127.0.0.1:49374:49374` \
                     you are fine; if you published it on 0.0.0.0 or to a LAN address, anyone \
                     on the network can call destructive MCP tools. Generate a token with \
                     `ai-memory generate-auth-token` and set AI_MEMORY_AUTH_TOKEN"
                );
            } else if auth_enabled && !local_addr.ip().is_loopback() {
                // Auth IS configured but the server is reachable from
                // the network on plain HTTP. Machine bearer credentials
                // ride cleartext — sniffable on the LAN. Advise the
                // operator to front with a TLS proxy. One-shot log at
                // startup, not refusal to serve (operators may be testing,
                // behind their own proxy already, etc.).
                tracing::warn!(
                    %local_addr,
                    "authentication is enabled but the server is bound to a \
                     non-loopback address on plain HTTP — bearer credentials travel \
                     cleartext on the network. Front ai-memory with a TLS-terminating \
                     reverse proxy (Caddy, Cloudflare Tunnel, nginx). See \
                     docs/https-via-proxy.md for copy-paste templates."
                );
            }
            let listener = keepalive_listener(listener, config.tcp_keepalive_secs);
            let shutdown_cancel = cancel.clone();
            let watcher_for_signal = watcher_cell.clone();
            let serve_result = {
                let serve = axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(async move {
                    let signal = shutdown.recv().await;
                    info!(signal, "shutdown signal received; draining");
                    shutdown_cancel.cancel();
                    if let Some(w) = watcher_for_signal.lock().await.as_mut() {
                        w.signal_stop();
                    }
                })
                .into_future();
                let mut serve = std::pin::pin!(serve);
                // Bound the drain. axum waits for every in-flight connection
                // to close, and a stateful or SSE MCP client never closes one
                // on its own — without this the shutdown outlives the
                // supervisor's own patience and ends in SIGKILL (#699).
                tokio::select! {
                    result = &mut serve => Some(result),
                    () = async {
                        cancel.cancelled().await;
                        tokio::time::sleep(SHUTDOWN_GRACE).await;
                    } => {
                        tracing::warn!(
                            grace_secs = SHUTDOWN_GRACE.as_secs(),
                            "connections still open past the shutdown grace period; exiting anyway"
                        );
                        None
                    }
                }
            };
            let watcher = watcher_cell.lock().await.take();
            stop_background_tasks_and_close_store(
                &cancel,
                watcher,
                maintenance_tasks,
                Some(profile_task),
                session_consolidation_task,
                &store,
            )
            .await;
            if let Some(serve_result) = serve_result {
                serve_result?;
            }
        }
    }
    Ok(())
}

/// What the HTTP transport is assembled from: everything `run` has opened and
/// validated by the time it binds the listener.
struct HttpSurface<'a> {
    config: &'a Config,
    args: &'a ServeArgs,
    store: &'a Store,
    wiki: &'a Wiki,
    server: &'a AiMemoryServer,
    cancel: &'a CancellationToken,
    ws: WorkspaceId,
    proj: ProjectId,
    sanitizer: &'a Sanitizer,
    active_project: &'a ActiveProject,
    consolidator: Option<Arc<Consolidator>>,
    llm_providers: LlmProviders,
    embedder: Option<Arc<dyn Embedder>>,
    provider_health: &'a ProviderHealth,
    session_consolidation_notify: Option<Arc<tokio::sync::Notify>>,
    profile_notify: Arc<tokio::sync::Notify>,
    bind: &'a str,
    human_mode: bool,
    trusted_proxy_cidrs: &'a [Cidr],
    cors_origins: &'a [String],
    /// Validated `[auth] oauth.*`; `None` without `--enable-oauth`.
    oauth: Option<OAuthSettings>,
}

/// The router `serve` hands to the listener.
struct HttpApp {
    router: axum::Router,
    /// Whether any authority is configured ([`AuthState::enabled`]).
    auth_enabled: bool,
}

/// Assemble every HTTP route, with its auth, host and base-path layers.
///
/// Split out of [`run`] so a test can drive the exact router `serve` listens
/// with, rather than a hand-built copy of it.
async fn build_http_app(surface: HttpSurface<'_>) -> Result<HttpApp> {
    let HttpSurface {
        config,
        args,
        store,
        wiki,
        server,
        cancel,
        ws,
        proj,
        sanitizer,
        active_project,
        consolidator,
        llm_providers,
        embedder,
        provider_health,
        session_consolidation_notify,
        profile_notify,
        bind,
        human_mode,
        trusted_proxy_cidrs,
        cors_origins,
        oauth,
    } = surface;
    let decay_params = config.decay.decay_params();
    let llm_configured = llm_providers.is_configured();
    let profile_llm = llm_providers.get(LlmWorkload::Profile).cloned();
    let server_clone = server.clone();
    // `Host`-header allowlist for the HTTP DNS-rebinding guard.
    // Sourced from Config (which already handles the
    // `AI_MEMORY_ALLOWED_HOSTS=a,b,c` env-string vs.
    // config.toml sequence forms via the string-or-vec
    // deserializer). Logged so operators can verify the
    // effective list against what they intended.
    info!(
        allowed_hosts = ?config.allowed_hosts,
        "HTTP Host-header allowlist"
    );
    // Default to stateless Streamable HTTP: each POST is serviced
    // independently and answered as plain `application/json`, so
    // stateless clients (OpenCode `type: "remote"`, curl) work
    // without an `mcp-remote` shim (issue #3). ai-memory's tools
    // are pure request-response and project resolution rides the
    // in-process `ActiveProject` pointer, not the transport
    // session — so session mode buys us nothing. `--http-stateful`
    // restores rmcp's session+SSE behaviour for legacy clients
    // that want it. rmcp 3 renamed the switch to
    // `legacy_session_mode` and scoped it: under the 2026-07-28
    // revision (SEP-2567) sessions no longer exist, so requests
    // negotiating that version are always served statelessly and
    // the flag only governs `initialize`-era versions.
    info!(
        stateful = args.http_stateful,
        "MCP Streamable HTTP transport mode"
    );
    let mcp_service = StreamableHttpService::new(
        move || Ok(server_clone.clone()),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_cancellation_token(cancel.child_token())
            .with_allowed_hosts(config.allowed_hosts.clone())
            .with_legacy_session_mode(args.http_stateful)
            .with_json_response(!args.http_stateful),
    );
    // Shared per-cwd project cache: the hook router owns it; the admin
    // router gets an awaited eviction hook so scope mutations can
    // proactively drop stale entries before the next hook re-resolves.
    let project_cache: ai_memory_hooks::ProjectCache =
        std::sync::Arc::new(tokio::sync::Mutex::new(ProjectCacheStore::default()));
    let scope_invalidator: ai_memory_mcp::ScopeInvalidator = {
        let cache = project_cache.clone();
        std::sync::Arc::new(
            move |target: ScopeInvalidation| -> std::pin::Pin<
                Box<dyn std::future::Future<Output = ()> + Send + 'static>,
            > {
                let cache = cache.clone();
                Box::pin(async move {
                    cache.lock().await.retain(|_, v| match target {
                        ScopeInvalidation::Project(proj) => v.1 != proj,
                        ScopeInvalidation::Workspace(ws) => v.0 != ws,
                    });
                })
            },
        )
    };
    // One shared counter set: the hook path writes it, /admin/status
    // reads it. Two instances would report zeros to the operator
    // while the real counts accumulated somewhere unreachable.
    let ingest_metrics = std::sync::Arc::new(ai_memory_core::IngestMetrics::default());
    let hooks = hook_router(HookState {
        ingest_metrics: ingest_metrics.clone(),
        workspace_id: ws,
        project_id: proj,
        writer: store.writer.clone(),
        reader: store.reader.clone(),
        wiki: wiki.clone(),
        consolidator: consolidator.clone(),
        sanitizer: sanitizer.clone(),
        project_cache: project_cache.clone(),
        active_project: active_project.clone(),
        ingest_semaphore: std::sync::Arc::new(tokio::sync::Semaphore::new(
            DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT,
        )),
        ingest_gates: ai_memory_hooks::IngestGates::default(),
        session_agents: ai_memory_hooks::SessionAgents::default(),
        project_briefs: ai_memory_hooks::ProjectBriefs::new(config.routing.brief_on_project_change),
        cwd_probes: ai_memory_hooks::CwdProbes::default().with_home_dir(config.home_dir.clone()),
        consolidate_on_session_end: config.consolidate_on_session_end,
        session_consolidation_notify,
        profile_notify: Some(profile_notify.clone()),
        capture_assistant_enabled: config.capture_assistant,
        assistant_excerpt_max_bytes: config.assistant_excerpt_max_bytes,
        claim_handoff_on_session_start: config.handoff.claim_on_session_start,
        deliver_handoff_on_session_start: config.handoff.deliver_on_session_start,
        deliver_recovery_on_session_start: config.recovery.deliver_on_session_start,
        create_handoff_on_session_end: config.handoff.create_on_session_end,
        per_user_slots: config.slots.per_user,
        subagent_sessions: std::sync::Arc::new(tokio::sync::Mutex::new(
            ai_memory_hooks::SubagentSessionSet::default(),
        )),
        ingest_rate: std::sync::Arc::new(tokio::sync::Mutex::new(
            ai_memory_hooks::IngestRateLimiter::new(
                config.hook_rate_per_sec.max(0.0),
                if config.hook_rate_burst > 0.0 {
                    config.hook_rate_burst
                } else {
                    config.hook_rate_per_sec.max(1.0)
                },
            ),
        )),
        home_dir: config.home_dir.clone(),
        trusted_proxy_identity: trusted_proxy_identity_enabled(&config.auth),
        mid_session_routing: config.routing.mid_session,
        profile: config.profile.clone(),
        ingest_drop_list: (*config.ingest.drop_list).clone(),
        record_tool_names: config.ingest.record_tool_names,
        index_file_paths: config.ingest.index_file_paths,
        // Benchmark-only escape (docs/benchmarks/README.md), read once
        // here so the hooks crate keeps making no environment reads.
        skip_wiki_checkpoints: benchmark_skip_wiki_checkpoints(),
    });
    let workstreams = workstream_router(WorkstreamState {
        writer: store.writer.clone(),
        reader: store.reader.clone(),
        sanitizer: sanitizer.clone(),
        wiki: wiki.clone(),
        data_dir: config.data_dir.clone(),
        home_dir: config.home_dir.clone(),
        trusted_proxy_identity: trusted_proxy_identity_enabled(&config.auth),
    });
    let admin = ai_memory_mcp::admin::admin_router_with_token_tool_retention(
        AdminState {
            compact_jobs: Default::default(),
            ingest_metrics: ingest_metrics.clone(),
            // The tool server's own instance, so /admin/metrics reads
            // what memory_query records.
            mcp_metrics: server.mcp_metrics(),
            writer: store.writer.clone(),
            reader: store.reader.clone(),
            wiki: wiki.clone(),
            llm_providers,
            auto_improve_require_approval: config.auto_improve.require_approval,
            auto_improve_require_approval_prefixes: config
                .auto_improve
                .require_approval_prefixes
                .clone(),
            auto_improve_review_config: auto_improve_review_config_from_settings(
                &config.auto_improve,
                config.consolidation.output_language.clone(),
                wiki.sanitizer().clone(),
            ),
            embedder: embedder.clone(),
            provider_health: provider_health.clone(),
            decay_params,
            contradiction_band_min: config.contradiction_band_min,
            contradiction_band_max: config.contradiction_band_max,
            data_dir: config.data_dir.clone(),
            db_path: store.db_path().to_path_buf(),
            bind: bind.to_owned(),
            home_dir: config.home_dir.clone(),
            bootstrap_gate: ai_memory_mcp::BootstrapGate::new(config.bootstrap_max_concurrent),
            token_pepper: config
                .auth
                .token_pepper
                .as_ref()
                .filter(|p| !p.trim().is_empty())
                .map(|p| ai_memory_store::TokenPepper::new(p.clone())),
            active_project: active_project.clone(),
            scope_invalidator: Some(scope_invalidator),
            trusted_proxy_identity: trusted_proxy_identity_enabled(&config.auth),
        },
        config.decay.breadth_weight,
        config.decay.observation_retention(),
        config.decay.ledger_retention(),
        config.decay.token_call_tool_retention_days,
        config.decay.compact_cold_episodic,
    );
    // Multi-rung auth assembly:
    //   - rung 0 (no bearer_token configured) → AuthState::new
    //     stays as-is, middleware injects anonymous actor.
    //   - rung 1 (bearer_token set, no token_pepper) → root_actor
    //     stamps writes with [auth].root_* identity.
    //   - token_pepper present → unknown bearers always route through
    //     the users-table lookup, including before the first user is
    //     created. Admin mode separately switches on a fresh
    //     store-backed users-exist read.
    let mut auth_state = AuthState::new(config.auth.bearer_token.clone())
        .with_secure_cookie(config.auth.secure_cookie);
    let root_user = config
        .auth
        .root_username
        .clone()
        .filter(|value| !value.trim().is_empty());
    let root_issuer = config
        .auth
        .root_issuer
        .clone()
        .filter(|value| !value.trim().is_empty());
    let root_subject = config
        .auth
        .root_subject
        .clone()
        .filter(|value| !value.trim().is_empty());
    if root_user.is_some() || root_issuer.is_some() {
        auth_state = auth_state.with_root_actor(ai_memory_core::ActorContext {
            user: root_user,
            issuer: root_issuer,
            sub: root_subject,
            name: config.auth.root_name.clone(),
            email: config.auth.root_email.clone(),
            ..ai_memory_core::ActorContext::default()
        });
    }
    if let Some(proxy_token) = config
        .auth
        .actor_proxy_bearer_token
        .as_ref()
        .filter(|s| !s.trim().is_empty())
    {
        auth_state = auth_state.with_trusted_proxy_bearer(proxy_token.clone());
    }
    if let Some(pepper) = config
        .auth
        .token_pepper
        .as_ref()
        .filter(|p| !p.trim().is_empty())
    {
        auth_state = auth_state.with_multiuser(
            ai_memory_store::TokenPepper::new(pepper.clone()),
            store.reader.clone(),
            store.writer.clone(),
        );
    }
    let recovery_token_hash = config
        .auth
        .recovery_token
        .as_ref()
        .map(ExposeSecret::expose_secret)
        .filter(|s| !s.trim().is_empty())
        .map(hash_session_secret);
    let root_username = config
        .auth
        .root_username
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "root".to_string());
    let human = HumanAuthRuntime {
        reader: store.reader.clone(),
        writer: store.writer.clone(),
        recovery_token_hash,
        root_username,
        root_name: config.auth.root_name.clone(),
        root_email: config.auth.root_email.clone(),
        reserved_passwords: reserved_human_passwords(&config.auth),
        trusted_proxy_cidrs: trusted_proxy_cidrs.to_vec(),
        limiter: Arc::new(LoginLimiter::default()),
    };
    // The OAuth page shares this runtime's login limiter and trusted proxies,
    // so a password guesser gets one budget across `/auth/login` and the page.
    let oauth_state = oauth.map(|settings| {
        let sign_in = oauth_sign_in(&config.auth, human_mode);
        // The pepper goes in exactly when the key method is offered, so the
        // page never lists a method the engine would refuse as unavailable.
        let pepper = config
            .auth
            .token_pepper
            .as_ref()
            .filter(|p| sign_in.api_key && !p.trim().is_empty())
            .map(|p| TokenPepper::new(p.clone()));
        OAuthState::new(
            settings,
            store.reader.clone(),
            store.writer.clone(),
            pepper,
            Some(human.clone()),
            sign_in,
        )
    });
    auth_state = auth_state.with_human_runtime(human, human_mode);
    if let Some(state) = &oauth_state {
        auth_state = auth_state.with_oauth(state.bearer());
    }
    let auth_state = Arc::new(auth_state);
    let auth_enabled = auth_state.enabled();
    let machine =
        mount_machine_routes(
            mcp_service,
            axum::Router::new().merge(hooks).merge(workstreams).merge(
                ai_memory_mcp::messages::router(ai_memory_mcp::messages::MessageState {
                    reader: store.reader.clone(),
                    writer: store.writer.clone(),
                    wiki: wiki.clone(),
                    trusted_proxy_identity: auth_state.actor_proxy_bearer().is_some(),
                }),
            ),
            store.reader.clone(),
            auth_state.clone(),
        );
    let admin = admin
        .merge(ai_memory_mcp::admin_profile::profile_admin_router(
            ai_memory_mcp::admin_profile::ProfileAdminState {
                reader: store.reader.clone(),
                writer: store.writer.clone(),
                wiki: wiki.clone(),
                llm: profile_llm.clone(),
                profile: config.profile.clone(),
                trusted_proxy_identity: trusted_proxy_identity_enabled(&config.auth),
            },
        ))
        .layer(DefaultBodyLimit::max(BOOTSTRAP_MAX_BODY_BYTES))
        .layer(axum::middleware::from_fn_with_state(
            auth_state.clone(),
            require_dual_auth,
        ));
    let configured_base_path = raw_base_path(args, config);
    let base_path = normalize_prefix(configured_base_path);
    if base_path.is_empty() && !configured_base_path.trim_matches('/').trim().is_empty() {
        tracing::warn!(
            raw = %configured_base_path,
            "configured base path is not a safe path prefix; serving at root instead",
        );
    }
    // Symmetric warning for `--web-slug` / `AI_MEMORY_WEB_SLUG`. The
    // original commit only warned on `base_path` downgrade, so an
    // operator who set `AI_MEMORY_WEB_SLUG=/web space` would have
    // their slug silently collapsed to the empty mount with no
    // signal — same hazard as base-path.
    let web_slug_normal = normalize_prefix(&args.web_slug);
    if web_slug_normal.is_empty() && !args.web_slug.trim_matches('/').trim().is_empty() {
        tracing::warn!(
            raw = %args.web_slug,
            "AI_MEMORY_WEB_SLUG is not a safe path prefix; serving the web UI at the base-path root instead",
        );
    }
    let base_href = web_base_href(configured_base_path, &args.web_slug);
    let web = split_web_routers_with_metrics(
        args.enable_web,
        store.reader.clone(),
        wiki.clone(),
        Some(ingest_metrics.clone()),
        WebMountSpec {
            enable_api: args.enable_api,
            web_ui_dir: args.web_ui_dir.as_deref(),
            cors_origins,
            web_slug: &args.web_slug,
            base_href: &base_href,
            base_path: &base_path,
            trusted_proxy_identity: trusted_proxy_identity_enabled(&config.auth),
            // The same embedder and rerank stage `memory_query`
            // holds (the stage shares its concurrency gate), so web
            // project search ranks like the MCP tool.
            recall: ai_memory_web::Recall {
                embedder: embedder.clone(),
                rerank: server.rerank_stage(),
            },
            runtime: Some(ai_memory_web::features::RuntimeFeatures {
                llm_configured,
                consolidate_on_session_end: config.consolidate_on_session_end,
                capture_assistant_default: config.capture_assistant,
                backfill_on_start: config.backfill_on_start,
                learning_scheduled: config.auto_improve.scheduler.enabled
                    && config.auto_improve.scheduler.interval_secs > 0
                    && config.auto_improve.scheduler.max_sessions_per_tick > 0,
                review_requires_approval: config.auto_improve.require_approval,
                review_approval_prefixes: config.auto_improve.require_approval_prefixes.clone(),
                maintenance_enabled: config.maintenance.enabled,
                retention_scheduled: config.maintenance.forget_sweep_interval_secs > 0,
                human_login: human_mode,
                observation_stream: config.retrieval.observation_stream,
            }),
            health: Some(Arc::new(ai_memory_web::health::HealthSources {
                ingest: ingest_metrics.clone(),
                providers: provider_health.clone(),
                probe: Arc::new(ServeHealthProbe {
                    writer: store.writer.clone(),
                    data_dir: config.data_dir.clone(),
                }),
            })),
        },
    )?;
    // HTML navigational 401/403 → builtin login / change-password.
    // Outer layer so it sees dual-auth responses; `/api/v1` stays JSON
    // (`html_auth_redirect_mw` skips that prefix). Builtin wiki returns
    // the cfg from split; custom SPA / web-off still builds one so the
    // layer always has concrete login/change-password targets.
    let html_auth = web.html_auth.unwrap_or_else(|| {
        Arc::new(HtmlAuthRedirectConfig::from_mount(
            &base_path,
            &args.web_slug,
        ))
    });
    let router = refuse_cross_origin_browser_requests(machine.merge(admin), auth_enabled)
        .merge(healthz_router())
        .merge(public_auth_router(auth_state.clone()))
        .merge(session_auth_router(auth_state.clone()))
        .merge(internal_auth_router(auth_state.clone()))
        .merge(layer_protected_web(
            web.protected,
            auth_state.clone(),
            html_auth,
            web.api_cors,
        ))
        .merge(web.public.layer(axum::middleware::from_fn_with_state(
            auth_state.clone(),
            expire_legacy_cookie_mw,
        )));
    #[cfg(not(feature = "management-ui"))]
    let management_ui_enabled = false;
    #[cfg(feature = "management-ui")]
    let management_ui_enabled = args.enable_management_ui;
    let router = if args.enable_session_management || management_ui_enabled {
        router.merge(ai_memory_mcp::session_management::router(
            ai_memory_mcp::session_management::SessionManagementState {
                reader: store.reader.clone(),
                writer: store.writer.clone(),
                wiki: wiki.clone(),
            },
            auth_state.clone(),
        ))
    } else {
        router
    };
    let router = if args.enable_self_service_keys || management_ui_enabled {
        router.merge(ai_memory_mcp::self_service_keys::router(
            ai_memory_mcp::self_service_keys::SelfServiceKeysState {
                reader: store.reader.clone(),
                writer: store.writer.clone(),
                pepper: config
                    .auth
                    .token_pepper
                    .clone()
                    .filter(|p| !p.trim().is_empty())
                    .map(TokenPepper::new),
            },
            auth_state.clone(),
        ))
    } else {
        router
    };
    #[cfg(feature = "management-ui")]
    let router = if management_ui_enabled {
        // Delegate forms to the same already-authenticated engine routers.
        let backend = router.clone();
        router.merge(ai_memory_web::management::router(&base_path, backend))
    } else {
        router
    };
    let router = mount_host_guarded(
        router,
        &base_path,
        &config.allowed_hosts,
        oauth_state.as_ref(),
    );
    // Mount `/favicon.ico` at the absolute HOST root — outside the
    // auth gate, outside `--base-path`, outside the `/web` nest.
    // Browsers auto-fetch `<host>/favicon.ico` without auth headers
    // regardless of where the app is mounted; routing it under
    // `/web` (as PR #79 originally did) made it unreachable to the
    // browser's automatic fetch. Negligible info leak — the icon
    // is the same embedded PNG anyone hitting `/web` already sees.
    let router = if args.enable_web {
        router.merge(ai_memory_web::favicon_router())
    } else {
        router
    };
    Ok(HttpApp {
        router,
        auth_enabled,
    })
}

/// Cooperative join budget for cancelled background maintenance tasks before
/// remaining handles are aborted ahead of [`close_store_within`].
const MAINTENANCE_STOP_GRACE: Duration = Duration::from_secs(1);

async fn stop_background_tasks_and_close_store(
    cancel: &CancellationToken,
    watcher: Option<WatcherHandle>,
    maintenance_tasks: Vec<tokio::task::JoinHandle<()>>,
    profile_task: Option<tokio::task::JoinHandle<()>>,
    session_consolidation_task: Option<tokio::task::JoinHandle<()>>,
    store: &Store,
) -> bool {
    stop_background_tasks_within(
        cancel,
        watcher,
        maintenance_tasks,
        profile_task,
        session_consolidation_task,
        SHUTDOWN_GRACE,
    )
    .await;
    close_store(store).await
}

async fn stop_background_tasks_within(
    cancel: &CancellationToken,
    mut watcher: Option<WatcherHandle>,
    mut maintenance_tasks: Vec<tokio::task::JoinHandle<()>>,
    profile_task: Option<tokio::task::JoinHandle<()>>,
    session_consolidation_task: Option<tokio::task::JoinHandle<()>>,
    grace: Duration,
) {
    cancel.cancel();
    if let Some(w) = watcher.as_mut() {
        w.signal_stop();
    }

    let maintenance_grace = grace.min(MAINTENANCE_STOP_GRACE);
    let drain_maintenance = async {
        for task in &mut maintenance_tasks {
            let _ = task.await;
        }
    };
    if tokio::time::timeout(maintenance_grace, drain_maintenance)
        .await
        .is_err()
    {
        for task in &maintenance_tasks {
            task.abort();
        }
        for task in maintenance_tasks {
            let _ = task.await;
        }
    }

    if let Some(mut w) = watcher {
        w.stop().await;
    }

    // The profile pass checks no cancellation mid-pass; a pass that is
    // mid-write finishes its current page within the grace period or is
    // aborted, and the next start resumes from its marks.
    if let Some(mut profile_task) = profile_task {
        match tokio::time::timeout(grace, &mut profile_task).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "profile worker join failed"),
            Err(_) => {
                tracing::warn!(
                    grace_secs = grace.as_secs(),
                    "profile worker did not stop within the shutdown grace period; exiting anyway"
                );
                profile_task.abort();
                let _ = profile_task.await;
            }
        }
    }

    if let Some(mut task) = session_consolidation_task {
        // Bounded like the drain above. The worker can be parked in
        // `claim_session_consolidation` or `release_session_consolidation`,
        // neither of which races the cancellation, behind the single-writer
        // actor's queue — an unbounded join here would sit outside the
        // shutdown bound entirely (#699).
        match tokio::time::timeout(grace, &mut task).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, "session consolidation worker join failed");
            }
            Err(_) => {
                tracing::warn!(
                    grace_secs = grace.as_secs(),
                    "session consolidation worker did not stop within the shutdown \
                     grace period; exiting anyway"
                );
                task.abort();
                let _ = task.await;
            }
        }
    }
}

/// Checkpoint the WAL and close the store's connections on the way out.
///
/// `main` ends the process without joining the store writer (detached tasks
/// still hold clones of its handle), so the connection is never closed and the
/// whole `-wal` is left for the next start to replay: 9 minutes for a 17.8 GB
/// one after a `VACUUM`. Bounded by [`SHUTDOWN_GRACE`] because the close queues
/// behind whatever the writer is running, and a stuck query must not turn a
/// stop back into a SIGKILL.
async fn close_store(store: &Store) -> bool {
    close_store_within(store, SHUTDOWN_GRACE).await
}

/// [`close_store`] with the deadline as a parameter, so a test can pin the
/// bound without waiting out the real one. `true` when the store closed in
/// time.
async fn close_store_within(store: &Store, grace: Duration) -> bool {
    if tokio::time::timeout(grace, store.close()).await.is_err() {
        tracing::warn!(
            grace_secs = grace.as_secs(),
            "store did not close within the shutdown grace period; exiting anyway"
        );
        return false;
    }
    true
}

/// Run [`Wiki::repair_link_index`] once in the background and log what it
/// did. A failure is logged, never fatal: the stored links stay as they
/// were and the next start tries again.
fn spawn_link_index_repair(wiki: Wiki, cancel: CancellationToken) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let started = std::time::Instant::now();
        match wiki.repair_link_index(|| cancel.is_cancelled()).await {
            Ok(summary) if summary.already_current => {}
            Ok(summary) if summary.recorded => info!(
                scanned = summary.scanned,
                changed = summary.changed,
                rows_removed = summary.rows_removed,
                rows_added = summary.rows_added,
                elapsed_ms = started.elapsed().as_millis(),
                version = ai_memory_wiki::LINK_SCANNER_VERSION,
                "link index repair completed"
            ),
            Ok(summary) if summary.cancelled => info!(
                scanned = summary.scanned,
                changed = summary.changed,
                "link index repair stopped by shutdown; it resumes at the next start"
            ),
            Ok(summary) => tracing::warn!(
                scanned = summary.scanned,
                changed = summary.changed,
                rows_removed = summary.rows_removed,
                rows_added = summary.rows_added,
                failed = summary.failed,
                "link index repair skipped pages it could not read; it runs again at the next start"
            ),
            Err(_) if cancel.is_cancelled() => {}
            Err(e) => tracing::warn!(error = %e, "link index repair failed (non-fatal)"),
        }
    })
}

#[allow(clippy::too_many_arguments)]
async fn start_maintenance_scheduler(
    settings: MaintenanceSettings,
    auto_improve: AutoImproveSettings,
    reader: ReaderPool,
    writer: WriterHandle,
    wiki: Wiki,
    embedder: Option<Arc<dyn Embedder>>,
    llm_providers: LlmProviders,
    decay: crate::config::DecaySettings,
    sessions: crate::config::SessionsSettings,
    dream: crate::config::DreamSettings,
    activity_clock: ai_memory_consolidate::ActivityClock,
    contradiction_band_min: f32,
    contradiction_band_max: f32,
    consolidate_on_session_end: bool,
    has_session_consolidator: bool,
    output_language: Option<String>,
    has_serve_lock: bool,
    cancel: CancellationToken,
) -> Vec<tokio::task::JoinHandle<()>> {
    let maintenance_enabled = settings.enabled;
    if !maintenance_enabled {
        info!("scheduled retention/lint/embed maintenance disabled");
    }

    let forget_sweep_interval_secs = settings.forget_sweep_interval_secs;
    let idle_end_after_hours = sessions.idle_end_after_hours;
    let idle_end_enabled = idle_end_after_hours > 0;
    let lint_interval_secs = settings.lint_interval_secs;
    let lint_llm = llm_providers.get(LlmWorkload::Lint).cloned();
    let lint_llm_interval_secs = scheduled_llm_lint_interval(
        maintenance_enabled,
        settings.lint_llm_interval_secs,
        lint_llm.is_some(),
    );
    let lint_turn = Arc::new(tokio::sync::Mutex::new(()));
    let embedding_backfill_interval_secs = settings.embedding_backfill_interval_secs;

    // A3 cold-cluster dedup targets the running server's configured embedder
    // coordinate; with no embedder it is `None`, making A3 a clean no-op even
    // when the flag is set (there are no stored vectors to cluster).
    let dedup_embedding = embedder
        .as_ref()
        .map(|e| ai_memory_consolidate::EmbeddingCoord {
            provider: e.provider().to_string(),
            model: e.model_identity(),
            dim: e.dim(),
        });

    let mut tasks = Vec::new();
    if maintenance_enabled && forget_sweep_interval_secs > 0 {
        let reader = reader.clone();
        let writer = writer.clone();
        let wiki = wiki.clone();
        let dedup_embedding = dedup_embedding.clone();
        let job_cancel = cancel.child_token();
        tasks.push(tokio::spawn(async move {
            let interval = std::time::Duration::from_secs(forget_sweep_interval_secs);
            let tick_cancel = job_cancel.clone();
            run_persisted_maintenance_job_with_cancel(
                writer.clone(),
                ai_memory_store::MaintenanceJob::ForgetSweep,
                interval,
                job_cancel,
                {
                    let reader = reader.clone();
                    move || {
                        let reader = reader.clone();
                        async move {
                            Ok(reader
                                .maintenance_job_last_success(
                                    ai_memory_store::MaintenanceJob::ForgetSweep,
                                )
                                .await?)
                        }
                    }
                },
                || jiff::Timestamp::now().as_microsecond(),
                move || {
                    let reader = reader.clone();
                    let writer = writer.clone();
                    let wiki = wiki.clone();
                    let decay = decay;
                    let dedup_embedding = dedup_embedding.clone();
                    let tick_cancel = tick_cancel.clone();
                    async move {
                        let started = std::time::Instant::now();
                        let outcome = run_scheduled_sweep_tick_with_cancel(
                            &reader,
                            &writer,
                            &wiki,
                            &decay.decay_params(),
                            decay.breadth_weight,
                            decay.observation_retention(),
                            decay.ledger_retention(),
                            decay.token_call_tool_retention_days,
                            decay.compact_cold_episodic,
                            decay.cold_cluster_dedup(dedup_embedding),
                            !idle_end_enabled,
                            &tick_cancel,
                        )
                        .await?;
                        if outcome.cancelled {
                            return Ok(());
                        }
                        if outcome.errors > 0 {
                            anyhow::bail!(
                                "scheduled forget sweep had {} scope errors",
                                outcome.errors
                            );
                        }
                        info!(
                            scopes = outcome.scopes,
                            candidates_evaluated = outcome.candidates_evaluated,
                            evicted = outcome.evicted,
                            compacted = outcome.compacted,
                            expired = outcome.expired,
                            hard_deleted = outcome.hard_deleted,
                            expired_messages = outcome.expired_messages,
                            observations_pruned = outcome.observations_pruned,
                            token_call_tools_pruned = outcome.token_call_tools_pruned,
                            abandoned_sessions_closed = outcome.abandoned_sessions_closed,
                            ledgers_pruned = outcome.ledgers_pruned,
                            ledger_bytes_pruned = outcome.ledger_bytes_pruned,
                            ledgers_undeleted = outcome.ledgers_undeleted,
                            errors = outcome.errors,
                            elapsed_ms = started.elapsed().as_millis(),
                            "scheduled forget sweep completed"
                        );
                        Ok(())
                    }
                },
            )
            .await;
        }));
    }

    // Hollow-project sweep: deletes project rows with no pages, sessions,
    // observations, handoffs, managed workstreams, agent messages (sent or
    // received, in any state), or auto-improvement data
    // once they are older than HOLLOW_PROJECT_MIN_AGE_DAYS. Safe by
    // construction — nothing exists to lose — which is why it runs
    // unconditionally under the maintenance flag with no extra config. Runs
    // once shortly after startup (so upgrades clean up immediately) and then
    // daily.
    if maintenance_enabled {
        /// A week of grace before a hollow row is considered noise, so a
        /// project created moments before its first real event is never
        /// racing the sweep.
        const HOLLOW_PROJECT_MIN_AGE_DAYS: u32 = 7;
        const PLANNER_STATS_REFRESH_INTERVAL: std::time::Duration =
            std::time::Duration::from_secs(60 * 60);
        const HOLLOW_SWEEP_TICKS: u64 = 24;
        /// Short startup delay so the sweep never competes with migration
        /// and first-request work on boot.
        const HOLLOW_SWEEP_STARTUP_DELAY: std::time::Duration = std::time::Duration::from_secs(60);
        let reader = reader.clone();
        let writer = writer.clone();
        let job_cancel = cancel.child_token();
        tasks.push(tokio::spawn(async move {
            tokio::select! {
                biased;
                () = job_cancel.cancelled() => return,
                () = tokio::time::sleep(HOLLOW_SWEEP_STARTUP_DELAY) => {}
            }
            let mut tick: u64 = 0;
            loop {
                if job_cancel.is_cancelled() {
                    return;
                }
                if tick.is_multiple_of(HOLLOW_SWEEP_TICKS) {
                    match writer
                        .sweep_hollow_projects(HOLLOW_PROJECT_MIN_AGE_DAYS)
                        .await
                    {
                        Ok(deleted) if deleted.is_empty() => {}
                        Ok(deleted) => info!(
                            count = deleted.len(),
                            projects = deleted.join(", "),
                            "hollow-project sweep deleted empty project rows"
                        ),
                        Err(_) if job_cancel.is_cancelled() => return,
                        Err(e) => tracing::warn!(error = %e, "hollow-project sweep failed"),
                    }
                }
                if job_cancel.is_cancelled() {
                    return;
                }
                refresh_live_planner_stats(&writer, &reader).await;
                tick = tick.wrapping_add(1);
                tokio::select! {
                    biased;
                    () = job_cancel.cancelled() => return,
                    () = tokio::time::sleep(PLANNER_STATS_REFRESH_INTERVAL) => {}
                }
            }
        }));
    }

    let lint_jobs = if maintenance_enabled {
        scheduled_lint_jobs(lint_interval_secs, lint_llm_interval_secs)
    } else {
        Vec::new()
    };
    for (interval_secs, job, pass) in lint_jobs {
        let reader = reader.clone();
        let writer = writer.clone();
        let wiki = wiki.clone();
        let llm = lint_llm.clone();
        let lint_turn = lint_turn.clone();
        let job_cancel = cancel.child_token();
        tasks.push(tokio::spawn(async move {
            let interval = std::time::Duration::from_secs(interval_secs);
            let tick_cancel = job_cancel.clone();
            run_persisted_maintenance_job_with_cancel(
                writer,
                job,
                interval,
                job_cancel,
                {
                    let reader = reader.clone();
                    move || {
                        let reader = reader.clone();
                        async move { Ok(reader.maintenance_job_last_success(job).await?) }
                    }
                },
                || jiff::Timestamp::now().as_microsecond(),
                move || {
                    let reader = reader.clone();
                    let wiki = wiki.clone();
                    let llm = llm.clone();
                    let lint_turn = lint_turn.clone();
                    let decay_params = decay.decay_params();
                    let tick_cancel = tick_cancel.clone();
                    async move {
                        let started = std::time::Instant::now();
                        let outcome = run_scheduled_lint_tick_with_cancel(
                            &reader,
                            &wiki,
                            llm.as_ref(),
                            decay_params,
                            contradiction_band_min,
                            contradiction_band_max,
                            pass,
                            &lint_turn,
                            &tick_cancel,
                        )
                        .await?;
                        if outcome.cancelled {
                            return Ok(());
                        }
                        if outcome.errors > 0 {
                            match pass {
                                ScheduledLintPass::Rules { .. } => anyhow::bail!(
                                    "scheduled rule-based lint had {} scope errors",
                                    outcome.errors
                                ),
                                ScheduledLintPass::Llm => anyhow::bail!(
                                    "scheduled LLM lint had {} scope errors",
                                    outcome.errors
                                ),
                            }
                        }
                        info!(
                            scopes = outcome.scopes,
                            findings = outcome.findings,
                            errors = outcome.errors,
                            elapsed_ms = started.elapsed().as_millis(),
                            "scheduled {} completed",
                            pass.label()
                        );
                        Ok(())
                    }
                },
            )
            .await;
        }));
    }

    // One-shot startup backfill (2.0): with an embedder present, pages
    // written before it existed - a fresh upgrade onto the default local
    // embedder, or a provider switch - get their vectors without any
    // maintenance config. Skips already-embedded pages, so a settled
    // store logs one cheap no-op pass. Runs in the background; startup
    // is never blocked on it.
    // The same worker runs periodic passes after the startup pass finishes,
    // so their provider calls cannot overlap on the same unembedded pages.
    let periodic_backfill = maintenance_enabled && embedding_backfill_interval_secs > 0;
    if let Some(embedder) = embedder {
        let reader = reader.clone();
        let writer = writer.clone();
        let wiki = wiki.clone();
        let job_cancel = cancel.child_token();
        tasks.push(tokio::spawn(async move {
            if job_cancel.is_cancelled() {
                return;
            }
            let started = std::time::Instant::now();
            info!("starting startup embedding backfill");
            match run_scheduled_embedding_backfill_tick_with_cancel(
                &reader,
                &writer,
                &wiki,
                &embedder,
                &job_cancel,
            )
            .await
            {
                Ok(outcome) => {
                    info!(
                        scopes = outcome.scopes,
                        embedded = outcome.embedded,
                        skipped = outcome.skipped,
                        failed = outcome.failed,
                        errors = outcome.errors,
                        cancelled = outcome.cancelled,
                        elapsed_ms = started.elapsed().as_millis(),
                        "startup embedding backfill completed"
                    );
                }
                Err(_) if job_cancel.is_cancelled() => return,
                Err(e) => tracing::warn!(error = %e, "startup embedding backfill failed"),
            }

            if periodic_backfill {
                let interval = std::time::Duration::from_secs(embedding_backfill_interval_secs);
                loop {
                    tokio::select! {
                        biased;
                        () = job_cancel.cancelled() => return,
                        () = tokio::time::sleep(interval) => {}
                    }
                    let started = std::time::Instant::now();
                    match run_scheduled_embedding_backfill_tick_with_cancel(
                        &reader,
                        &writer,
                        &wiki,
                        &embedder,
                        &job_cancel,
                    )
                    .await
                    {
                        Ok(outcome) if outcome.cancelled => return,
                        Ok(outcome) => info!(
                            scopes = outcome.scopes,
                            embedded = outcome.embedded,
                            skipped = outcome.skipped,
                            failed = outcome.failed,
                            errors = outcome.errors,
                            elapsed_ms = started.elapsed().as_millis(),
                            "scheduled embedding backfill completed"
                        ),
                        Err(_) if job_cancel.is_cancelled() => return,
                        Err(e) => tracing::warn!(error = %e, "scheduled embedding backfill failed"),
                    }
                }
            }
        }));
    } else if periodic_backfill {
        tracing::warn!(
            "maintenance.embedding_backfill_interval_secs is set but no embedder is configured"
        );
    }

    let scheduler = auto_improve.scheduler.clone();
    // `max_sessions_per_tick = 0` is the documented off switch for the whole
    // scheduler, experience pass included; a task provider must not revive it.
    if !scheduler.enabled || scheduler.interval_secs == 0 || scheduler.max_sessions_per_tick == 0 {
        info!("auto-improve scheduler disabled; manual auto-improve remains available");
    } else if llm_providers.get(LlmWorkload::AutoImprove).is_some()
        || (scheduler.experience_every_sessions > 0
            && llm_providers.get(LlmWorkload::Experience).is_some())
    {
        let providers = llm_providers.clone();
        let reader = reader.clone();
        let writer = writer.clone();
        let wiki = wiki.clone();
        let scheduler_settings = ScheduledAutoImproveSettings {
            review: auto_improve_review_config_from_settings(
                &auto_improve,
                output_language.clone(),
                wiki.sanitizer().clone(),
            ),
            require_approval: auto_improve.require_approval,
            require_approval_prefixes: auto_improve.require_approval_prefixes.clone(),
            min_session_age_secs: scheduler.min_session_age_secs,
            max_sessions_per_tick: scheduler.max_sessions_per_tick,
            experience: (scheduler.experience_every_sessions > 0).then(|| {
                ai_memory_consolidate::ExperienceConfig {
                    sessions: scheduler.experience_sessions.max(1),
                    min_new_sessions: scheduler.experience_every_sessions,
                    entropy_filter: scheduler.experience_entropy_filter,
                    output_language: output_language.clone(),
                    ..ai_memory_consolidate::ExperienceConfig::default()
                }
            }),
        };
        if has_serve_lock {
            match writer
                .park_interrupted_auto_improve_claims(jiff::Timestamp::now())
                .await
            {
                Ok(parked) => {
                    for claim in parked {
                        tracing::warn!(
                            workspace = %claim.workspace_id,
                            project = %claim.project_id,
                            session_id = %claim.session_id,
                            "parked interrupted auto-improve scheduler claim from prior server run; rerun manually with `ai-memory auto-improve --session-id {}`",
                            claim.session_id
                        );
                    }
                }
                Err(e) => tracing::warn!(
                    error = %e,
                    "failed to park interrupted auto-improve scheduler claims on startup"
                ),
            }
        }
        match ai_memory_consolidate::initialize_auto_improve_scheduler_scopes(&reader, &writer)
            .await
        {
            Ok((scopes, errors)) => info!(
                scopes,
                errors, "auto-improve scheduler startup scope initialization completed"
            ),
            Err(e) => tracing::warn!(
                error = %e,
                "auto-improve scheduler startup scope initialization failed"
            ),
        }
        let job_cancel = cancel.child_token();
        tasks.push(tokio::spawn(async move {
            let interval = std::time::Duration::from_secs(scheduler.interval_secs);
            // Sleep after each complete tick instead of driving work from a
            // fixed-rate interval. If reviewing all projects takes longer than
            // `interval`, the next tick is delayed rather than overlapping the
            // still-running one.
            loop {
                tokio::select! {
                    biased;
                    () = job_cancel.cancelled() => return,
                    () = tokio::time::sleep(interval) => {}
                }
                let started = std::time::Instant::now();
                let tick_res = tokio::select! {
                    biased;
                    () = job_cancel.cancelled() => return,
                    res = run_auto_improve_scheduler_tick_until(
                        &reader,
                        &writer,
                        &wiki,
                        &providers,
                        &scheduler_settings,
                        || job_cancel.is_cancelled(),
                    ) => res,
                };
                if job_cancel.is_cancelled() {
                    return;
                }
                match tick_res {
                    Ok(outcome) => info!(
                        scopes = outcome.scopes,
                        scopes_with_candidates = outcome.scopes_with_candidates,
                        reviewed = outcome.reviewed,
                        skipped = outcome.skipped,
                        errors = outcome.errors,
                        elapsed_ms = started.elapsed().as_millis(),
                        "scheduled auto-improve tick completed"
                    ),
                    Err(e) => {
                        tracing::warn!(error = %e, "scheduled auto-improve tick failed")
                    }
                };
            }
        }));
    } else {
        info!("auto-improve scheduler enabled but no LLM provider is configured; job not started");
    }

    // B2/B3/B4 — the opt-in LLM dream pass. OFF by default; it starts only when
    // `[dream] enabled` is set AND a provider AND an embedder are configured (a
    // provider-less store keeps the zero-LLM A3 path, invariant #13). It never
    // contends with live work: it runs only after `idle_window_secs` of quiet and
    // cancels the moment activity resumes (invariant #5, cancellable + bounded).
    if dream.enabled {
        match (
            llm_providers.get(LlmWorkload::Dream).cloned(),
            dedup_embedding.clone(),
        ) {
            (Some(llm), Some(embedding)) => {
                let reader = reader.clone();
                let wiki = wiki.clone();
                let activity_clock = activity_clock.clone();
                let interval = std::time::Duration::from_secs(dream.effective_interval_secs());
                let dream_output_language = output_language.clone();
                let job_cancel = cancel.child_token();
                tasks.push(tokio::spawn(async move {
                    run_dream_scheduler_loop(
                        reader,
                        wiki,
                        llm,
                        decay,
                        dream,
                        embedding,
                        activity_clock,
                        interval,
                        dream_output_language,
                        job_cancel,
                    )
                    .await;
                }));
            }
            (None, _) => info!(
                "dream pass enabled but no LLM provider is configured; job not started (the zero-LLM A3 path is unaffected)"
            ),
            (_, None) => info!(
                "dream pass enabled but no embedder is configured; job not started (nothing to cluster)"
            ),
        }
    }

    // Idle session auto-end: end the open sessions that never received a
    // `SessionEnd` (crashed harness, closed terminal, timed-out hook) with
    // the effects the hook path would have given them — summary page and
    // consolidation job, never a handoff. Bounded batch every fixed
    // interval; the scan is stateless and idempotent (the writer-side
    // `ended_at IS NULL` CAS plus the conditional page write make a double
    // end impossible), so it needs no persisted cadence state.
    if maintenance_enabled && idle_end_enabled {
        let writer = writer.clone();
        let reader = reader.clone();
        let wiki = wiki.clone();
        let job_cancel = cancel.child_token();
        tasks.push(tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(
                ai_memory_hooks::IDLE_END_INTERVAL_SECS,
            ));
            // The first tick fires immediately; let the server come up and
            // the writer settle before the first scan.
            tokio::select! {
                biased;
                () = job_cancel.cancelled() => return,
                _ = interval.tick() => {}
            }
            loop {
                tokio::select! {
                    biased;
                    () = job_cancel.cancelled() => return,
                    _ = interval.tick() => {}
                }
                let now_us = jiff::Timestamp::now().as_microsecond();
                // The config load bounds the value to a microsecond-safe
                // range; the checked arithmetic is the runtime belt (an
                // overflow would flip the cutoff and mass-end sessions).
                let Some(cutoff_us) = i64::from(idle_end_after_hours)
                    .checked_mul(3_600_000_000)
                    .and_then(|window_us| now_us.checked_sub(window_us))
                else {
                    tracing::warn!(
                        idle_end_after_hours,
                        "idle session auto-end tick: cutoff arithmetic overflowed; skipping this pass"
                    );
                    continue;
                };
                // Over-fetch the selection past the active-run sessions:
                // the tick excludes them (their lifecycle belongs to the
                // run), and the exclusion must not starve the batch bound
                // behind a backlog of persistently excluded sessions.
                let active_runs = match reader
                    .active_managed_run_native_session_ids()
                    .await
                {
                    Ok(active_runs) => active_runs,
                    Err(_) if job_cancel.is_cancelled() => return,
                    Err(error) => {
                        tracing::warn!(error = %error, "idle session auto-end run check failed");
                        continue;
                    }
                };
                let idle = match reader
                    .idle_open_sessions(
                        cutoff_us,
                        ai_memory_hooks::IDLE_END_BATCH
                            .saturating_add(active_runs.len()),
                    )
                    .await
                {
                    Ok(idle) => idle,
                    Err(_) if job_cancel.is_cancelled() => return,
                    Err(error) => {
                        tracing::warn!(error = %error, "idle session auto-end selection failed");
                        continue;
                    }
                };
                if idle.is_empty() || job_cancel.is_cancelled() {
                    continue;
                }
                let idle_end_input = ai_memory_hooks::IdleEndTickInput {
                    writer: &writer,
                    reader: &reader,
                    wiki: &wiki,
                    sessions: idle,
                    now_us: jiff::Timestamp::now().as_microsecond(),
                    consolidate_on_session_end,
                    has_consolidator: has_session_consolidator,
                };
                let tick_res = tokio::select! {
                    biased;
                    () = job_cancel.cancelled() => return,
                    res = ai_memory_hooks::run_idle_end_tick(&idle_end_input) => res,
                };
                match tick_res {
                    // Success is the tick's own log (idle_end.rs); the
                    // scheduler only surfaces failures.
                    Ok(_outcome) => {}
                    Err(_) if job_cancel.is_cancelled() => return,
                    Err(error) => tracing::warn!(error = %error, "idle session auto-end tick failed"),
                }
            }
        }));
    }

    if tasks.is_empty() {
        info!("scheduled maintenance enabled but all intervals are disabled");
    } else {
        info!(jobs = tasks.len(), "scheduled maintenance started");
    }
    tasks
}

/// The B3 dream scheduler loop: on its interval, run the dream pass across every
/// scope ONLY when the operator has been idle for the configured window, and
/// cancel the in-flight run the moment activity resumes. A cheap watcher task
/// flips the shared [`ai_memory_consolidate::DreamCancel`] when the activity
/// clock advances past the run's start; `run_dream_pass` polls it between
/// clusters.
#[allow(clippy::too_many_arguments)]
async fn run_dream_scheduler_loop(
    reader: ReaderPool,
    wiki: Wiki,
    llm: Arc<dyn LlmProvider>,
    decay: crate::config::DecaySettings,
    dream: crate::config::DreamSettings,
    embedding: ai_memory_consolidate::EmbeddingCoord,
    activity_clock: ai_memory_consolidate::ActivityClock,
    interval: std::time::Duration,
    output_language: Option<String>,
    shutdown_cancel: CancellationToken,
) {
    /// How often the cancel watcher samples the activity clock during a run.
    const DREAM_ACTIVITY_POLL: std::time::Duration = std::time::Duration::from_secs(2);
    let cfg = dream.dream_config(Some(embedding), output_language);
    let decay_params = decay.decay_params();
    loop {
        tokio::select! {
            biased;
            () = shutdown_cancel.cancelled() => return,
            () = tokio::time::sleep(interval) => {}
        }
        let now_us = jiff::Timestamp::now().as_microsecond();
        if !ai_memory_consolidate::dream_idle_ready(&cfg, activity_clock.last_activity_us(), now_us)
        {
            continue;
        }

        // Cancel-on-activity (and on server shutdown): snapshot the last
        // activity, then spawn a watcher that flips the cancel as soon as the
        // clock moves past that snapshot or `shutdown_cancel` triggers.
        let cancel = ai_memory_consolidate::DreamCancel::new();
        let run_start_activity = activity_clock.last_activity_us();
        let watcher = {
            let cancel = cancel.clone();
            let activity_clock = activity_clock.clone();
            let shutdown_cancel = shutdown_cancel.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        () = shutdown_cancel.cancelled() => {
                            cancel.cancel();
                            return;
                        }
                        () = tokio::time::sleep(DREAM_ACTIVITY_POLL) => {}
                    }
                    if activity_clock.last_activity_us() > run_start_activity {
                        cancel.cancel();
                        return;
                    }
                }
            })
        };

        let started = std::time::Instant::now();
        let scopes = match reader.list_all_scopes().await {
            Ok(scopes) => scopes,
            Err(_) if shutdown_cancel.is_cancelled() => {
                watcher.abort();
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "dream scheduler: could not list scopes; skipping tick");
                watcher.abort();
                continue;
            }
        };
        let mut merged = 0usize;
        let mut superseded = 0usize;
        let mut cancelled = false;
        for scope in scopes {
            if cancel.is_cancelled() || shutdown_cancel.is_cancelled() {
                cancelled = true;
                break;
            }
            match ai_memory_consolidate::run_dream_pass(
                &reader,
                &wiki,
                Some(llm.as_ref()),
                scope.workspace_id,
                scope.project_id,
                &decay_params,
                decay.breadth_weight,
                &cfg,
                &cancel,
                false,
            )
            .await
            {
                Ok(report) => {
                    merged += report.clusters_merged;
                    superseded += report.pages_superseded;
                    cancelled |= report.cancelled;
                }
                Err(_) if shutdown_cancel.is_cancelled() => {
                    cancelled = true;
                    break;
                }
                Err(error) => tracing::warn!(
                    workspace = %scope.workspace_name,
                    project = %scope.project_name,
                    %error,
                    "dream pass failed for scope"
                ),
            }
        }
        watcher.abort();
        if shutdown_cancel.is_cancelled() {
            return;
        }
        info!(
            merged,
            superseded,
            cancelled,
            elapsed_ms = started.elapsed().as_millis(),
            "dream pass tick completed"
        );
    }
}

/// How long a session may sit open with no activity before the scheduled
/// sweep closes it (safety net) — deliberately much more
/// conservative than the `SessionStart`-triggered backfill-close's 15
/// minutes (`ai_memory_hooks::router::BACKFILL_CLOSE_MIN_IDLE`), since this
/// path has no positive "someone is continuing the work" signal at all; it
/// is a blind time-based guess and must essentially never fire on a
/// genuinely slow-but-alive session.
const ABANDONED_SESSION_CUTOFF: std::time::Duration = std::time::Duration::from_secs(48 * 60 * 60);

#[derive(Debug, Default)]
struct ScheduledSweepTickOutcome {
    scopes: usize,
    candidates_evaluated: usize,
    evicted: usize,
    compacted: usize,
    expired: usize,
    hard_deleted: usize,
    expired_messages: usize,
    observations_pruned: usize,
    token_call_tools_pruned: usize,
    ledgers_pruned: usize,
    ledger_bytes_pruned: u64,
    ledgers_undeleted: usize,
    errors: usize,
    /// Sessions closed by the abandoned-session safety net (no usage, no
    /// consolidation — see `ai_memory_store::ops::close_abandoned_sessions`).
    abandoned_sessions_closed: u64,
    cancelled: bool,
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn run_scheduled_sweep_tick(
    reader: &ReaderPool,
    writer: &WriterHandle,
    wiki: &Wiki,
    decay: &ai_memory_store::DecayParams,
    breadth_weight: f64,
    retention: ObservationRetention,
    ledgers: ai_memory_consolidate::LedgerRetention,
    token_call_tool_retention_days: i64,
    compact_cold_episodic: bool,
    dedup: ai_memory_consolidate::ColdClusterDedup,
    close_abandoned_sessions: bool,
) -> Result<ScheduledSweepTickOutcome> {
    run_scheduled_sweep_tick_with_cancel(
        reader,
        writer,
        wiki,
        decay,
        breadth_weight,
        retention,
        ledgers,
        token_call_tool_retention_days,
        compact_cold_episodic,
        dedup,
        close_abandoned_sessions,
        &CancellationToken::new(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_scheduled_sweep_tick_with_cancel(
    reader: &ReaderPool,
    writer: &WriterHandle,
    wiki: &Wiki,
    decay: &ai_memory_store::DecayParams,
    breadth_weight: f64,
    retention: ObservationRetention,
    ledgers: ai_memory_consolidate::LedgerRetention,
    token_call_tool_retention_days: i64,
    compact_cold_episodic: bool,
    dedup: ai_memory_consolidate::ColdClusterDedup,
    close_abandoned_sessions: bool,
    cancel: &CancellationToken,
) -> Result<ScheduledSweepTickOutcome> {
    if cancel.is_cancelled() {
        return Ok(ScheduledSweepTickOutcome {
            cancelled: true,
            ..ScheduledSweepTickOutcome::default()
        });
    }
    let scopes = reader.list_all_scopes().await?;
    let mut outcome = ScheduledSweepTickOutcome {
        scopes: scopes.len(),
        ..ScheduledSweepTickOutcome::default()
    };

    for scope in scopes {
        if cancel.is_cancelled() {
            outcome.cancelled = true;
            return Ok(outcome);
        }
        let sweep_res = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                outcome.cancelled = true;
                return Ok(outcome);
            }
            res = ai_memory_consolidate::run_sweep_with_token_tool_retention(
                reader,
                writer,
                Some(wiki),
                scope.workspace_id,
                scope.project_id,
                decay,
                breadth_weight,
                retention,
                compact_cold_episodic,
                dedup.clone(),
                ledgers,
                token_call_tool_retention_days,
                false,
            ) => res,
        };
        match sweep_res {
            Ok(report) => {
                outcome.candidates_evaluated += report.candidates_evaluated;
                outcome.evicted += report.evicted.iter().filter(|page| page.deleted).count();
                outcome.compacted += report
                    .compacted
                    .iter()
                    .filter(|page| page.compacted)
                    .count();
                outcome.expired += report.expired.len();
                outcome.hard_deleted += report.hard_deleted;
                outcome.expired_messages += report.expired_messages;
                outcome.observations_pruned += report.observations_pruned;
                outcome.token_call_tools_pruned += report.token_call_tools_pruned;
                outcome.ledgers_pruned += report.ledgers_pruned;
                outcome.ledger_bytes_pruned += report.ledger_bytes_pruned;
                outcome.ledgers_undeleted += report.ledgers_undeleted;
            }
            Err(_) if cancel.is_cancelled() => {
                outcome.cancelled = true;
                return Ok(outcome);
            }
            Err(e) => {
                outcome.errors += 1;
                tracing::warn!(
                    workspace = %scope.workspace_name,
                    project = %scope.project_name,
                    error = %e,
                    "scheduled forget sweep failed for scope"
                );
            }
        }
    }

    if cancel.is_cancelled() {
        outcome.cancelled = true;
        return Ok(outcome);
    }

    if close_abandoned_sessions {
        let cutoff_us = jiff::Timestamp::now().as_microsecond()
            - i64::try_from(ABANDONED_SESSION_CUTOFF.as_micros()).unwrap_or(i64::MAX);
        match writer.close_abandoned_sessions(cutoff_us).await {
            Ok(closed) => outcome.abandoned_sessions_closed = closed,
            Err(_) if cancel.is_cancelled() => {
                outcome.cancelled = true;
                return Ok(outcome);
            }
            Err(e) => {
                outcome.errors += 1;
                tracing::warn!(error = %e, "scheduled abandoned-session close failed");
            }
        }
    }

    if cancel.is_cancelled() {
        outcome.cancelled = true;
        return Ok(outcome);
    }

    refresh_live_planner_stats(writer, reader).await;

    Ok(outcome)
}

async fn refresh_live_planner_stats(writer: &WriterHandle, reader: &ReaderPool) {
    match writer.optimize_planner_stats().await {
        Ok(()) => reader.refresh_planner_stats(),
        Err(e) => tracing::warn!(error = %e, "scheduled planner-statistics refresh failed"),
    }
}

#[derive(Debug, Default)]
struct ScheduledLintTickOutcome {
    scopes: usize,
    findings: usize,
    errors: usize,
    cancelled: bool,
}

/// The interval of the scheduled LLM lint pass (#2021), or 0 when it does not
/// run. It is opt-in, and without a lint provider it is skipped with one
/// warning, so a zero-LLM server keeps exactly the rule-based schedule
/// (invariant #13).
fn scheduled_llm_lint_interval(maintenance_enabled: bool, secs: u64, has_provider: bool) -> u64 {
    if !maintenance_enabled || secs == 0 {
        return 0;
    }
    if !has_provider {
        tracing::warn!(
            "[maintenance] lint_llm_interval_secs is set but no LLM provider serves lint; \
             the scheduled LLM lint pass is skipped"
        );
        return 0;
    }
    secs
}

/// The scheduled lint jobs to start: `(interval_secs, job, pass)` for each
/// interval that is not 0. While the LLM pass runs, the rule pass keeps its
/// findings in the report instead of dropping them a day later.
fn scheduled_lint_jobs(
    rule_secs: u64,
    llm_secs: u64,
) -> Vec<(u64, ai_memory_store::MaintenanceJob, ScheduledLintPass)> {
    [
        (
            rule_secs,
            ai_memory_store::MaintenanceJob::RuleLint,
            ScheduledLintPass::Rules {
                keep_llm_findings: llm_secs > 0,
            },
        ),
        (
            llm_secs,
            ai_memory_store::MaintenanceJob::LlmLint,
            ScheduledLintPass::Llm,
        ),
    ]
    .into_iter()
    .filter(|(secs, _, _)| *secs > 0)
    .collect()
}

/// Which lint a scheduled tick runs over every scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScheduledLintPass {
    /// Rule-based findings only (`[maintenance] lint_interval_secs`).
    /// `keep_llm_findings` copies the last LLM pass's findings into the new
    /// report while the scheduled LLM pass is on.
    Rules { keep_llm_findings: bool },
    /// Rule-based findings plus the LLM contradiction pass
    /// (`[maintenance] lint_llm_interval_secs`, #2021).
    Llm,
}

impl ScheduledLintPass {
    fn label(self) -> &'static str {
        match self {
            Self::Rules { .. } => "rule-based lint",
            Self::Llm => "LLM lint",
        }
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn run_scheduled_lint_tick(
    reader: &ReaderPool,
    wiki: &Wiki,
    llm: Option<&Arc<dyn LlmProvider>>,
    decay: ai_memory_store::DecayParams,
    contradiction_band_min: f32,
    contradiction_band_max: f32,
    pass: ScheduledLintPass,
    turn: &tokio::sync::Mutex<()>,
) -> Result<ScheduledLintTickOutcome> {
    run_scheduled_lint_tick_with_cancel(
        reader,
        wiki,
        llm,
        decay,
        contradiction_band_min,
        contradiction_band_max,
        pass,
        turn,
        &CancellationToken::new(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_scheduled_lint_tick_with_cancel(
    reader: &ReaderPool,
    wiki: &Wiki,
    llm: Option<&Arc<dyn LlmProvider>>,
    decay: ai_memory_store::DecayParams,
    contradiction_band_min: f32,
    contradiction_band_max: f32,
    pass: ScheduledLintPass,
    turn: &tokio::sync::Mutex<()>,
    cancel: &CancellationToken,
) -> Result<ScheduledLintTickOutcome> {
    // Both scheduled lint jobs rewrite each project's `_lint/report.md`, and
    // the rule pass copies the LLM pass's findings from it: they take turns.
    let _turn = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            return Ok(ScheduledLintTickOutcome {
                cancelled: true,
                ..ScheduledLintTickOutcome::default()
            });
        }
        guard = turn.lock() => guard,
    };
    let scopes = reader.list_all_scopes().await?;
    let mut outcome = ScheduledLintTickOutcome {
        scopes: scopes.len(),
        ..ScheduledLintTickOutcome::default()
    };

    for scope in scopes {
        if cancel.is_cancelled() {
            outcome.cancelled = true;
            return Ok(outcome);
        }
        let lint_res = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                outcome.cancelled = true;
                return Ok(outcome);
            }
            res = run_lint(
                reader,
                wiki,
                llm,
                scope.workspace_id,
                scope.project_id,
                ai_memory_consolidate::LintOptions {
                    dry_run: false,
                    use_llm: pass == ScheduledLintPass::Llm,
                    decay,
                    // The A5 embedding-band detector stays on the user-invoked
                    // `memory_lint` / admin lint, not the background passes.
                    embedding: None,
                    contradiction_band_min,
                    contradiction_band_max,
                    keep_llm_findings: match pass {
                        ScheduledLintPass::Rules { keep_llm_findings } => keep_llm_findings,
                        // A scope whose LLM call fails keeps its last findings.
                        ScheduledLintPass::Llm => true,
                    },
                    repo_root: None,
                    client_code_stale: Vec::new(),
                },
            ) => res,
        };
        match lint_res {
            Ok(report) => outcome.findings += report.findings.len(),
            Err(_) if cancel.is_cancelled() => {
                outcome.cancelled = true;
                return Ok(outcome);
            }
            Err(e) => {
                outcome.errors += 1;
                tracing::warn!(
                    workspace = %scope.workspace_name,
                    project = %scope.project_name,
                    error = %e,
                    "scheduled lint failed for scope"
                );
            }
        }
    }

    Ok(outcome)
}

#[derive(Debug, Default)]
struct ScheduledEmbeddingBackfillTickOutcome {
    scopes: usize,
    embedded: usize,
    /// Pages that already had a current embedding. Reported because a
    /// tick that skipped everything and a tick that had nothing to do
    /// are otherwise indistinguishable in the log.
    skipped: usize,
    failed: usize,
    errors: usize,
    cancelled: bool,
}

#[cfg(test)]
async fn run_scheduled_embedding_backfill_tick(
    reader: &ReaderPool,
    writer: &WriterHandle,
    wiki: &Wiki,
    embedder: &Arc<dyn Embedder>,
) -> Result<ScheduledEmbeddingBackfillTickOutcome> {
    run_scheduled_embedding_backfill_tick_with_cancel(
        reader,
        writer,
        wiki,
        embedder,
        &CancellationToken::new(),
    )
    .await
}

async fn run_scheduled_embedding_backfill_tick_with_cancel(
    reader: &ReaderPool,
    writer: &WriterHandle,
    wiki: &Wiki,
    embedder: &Arc<dyn Embedder>,
    cancel: &CancellationToken,
) -> Result<ScheduledEmbeddingBackfillTickOutcome> {
    if cancel.is_cancelled() {
        return Ok(ScheduledEmbeddingBackfillTickOutcome {
            cancelled: true,
            ..ScheduledEmbeddingBackfillTickOutcome::default()
        });
    }
    let scopes = reader.list_all_scopes().await?;
    let mut outcome = ScheduledEmbeddingBackfillTickOutcome {
        scopes: scopes.len(),
        ..ScheduledEmbeddingBackfillTickOutcome::default()
    };

    for scope in scopes {
        if cancel.is_cancelled() {
            outcome.cancelled = true;
            return Ok(outcome);
        }
        let backfill_res = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                outcome.cancelled = true;
                return Ok(outcome);
            }
            res = run_embedding_backfill(
                reader,
                writer,
                wiki,
                embedder,
                scope.workspace_id,
                scope.project_id,
                EmbedBackfillOptions::default(),
            ) => res,
        };
        match backfill_res {
            Ok(counts) => {
                outcome.embedded += counts.embedded;
                outcome.skipped += counts.skipped;
                outcome.failed += counts.failed;
            }
            Err(_) if cancel.is_cancelled() => {
                outcome.cancelled = true;
                return Ok(outcome);
            }
            Err(e) => {
                outcome.errors += 1;
                tracing::warn!(
                    workspace = %scope.workspace_name,
                    project = %scope.project_name,
                    error = %e,
                    "scheduled embedding backfill failed for scope"
                );
            }
        }
    }

    Ok(outcome)
}

fn auto_improve_review_config_from_settings(
    settings: &AutoImproveSettings,
    output_language: Option<String>,
    sanitizer: Sanitizer,
) -> AutoImproveReviewConfig {
    AutoImproveReviewConfig {
        min_observations: settings.min_observations,
        min_session_duration_secs: settings.min_session_duration_secs,
        min_confidence: settings.min_confidence,
        max_input_tokens: settings.max_input_tokens,
        max_output_tokens: settings.max_output_tokens,
        max_proposals_per_run: settings.max_proposals_per_run,
        include_raw_fallback: settings.include_raw_fallback,
        include_global_titles: settings.include_global_titles,
        proposal_actor: settings.proposal_actor.clone(),
        pending_path: settings.pending_path.clone(),
        max_patchable_pages: settings.max_patchable_pages,
        patchable_page_prefixes: settings.patchable_page_prefixes.clone(),
        max_patchable_body_chars: settings.max_patchable_body_chars,
        max_edits_per_proposal: settings.max_edits_per_proposal,
        max_edit_content_chars: settings.max_edit_content_chars,
        max_changed_chars_per_proposal: settings.max_changed_chars_per_proposal,
        max_patch_edits_per_run: settings.max_patch_edits_per_run,
        max_rejection_context: settings.max_rejection_context,
        rejection_context_days: settings.rejection_context_days,
        max_final_body_chars: settings.max_final_body_chars,
        max_rule_page_tokens: settings.max_rule_page_tokens,
        max_procedure_page_tokens: settings.max_procedure_page_tokens,
        eval: ai_memory_consolidate::AutoImproveEvalConfig {
            enabled: settings.eval.enabled,
            command: settings.eval.command.clone(),
            builtin: settings.eval.builtin.trim().to_owned(),
            timeout_secs: settings.eval.timeout_secs,
            targets: settings.eval.targets.clone(),
            min_delta: settings.eval.min_delta,
        },
        sanitizer,
        output_language,
    }
}

/// The retrieval-benchmark escape hatch (docs/benchmarks/README.md): the
/// LongMemEval harness replays ~24k session ends through one server, and
/// each SessionEnd auto-commit walks a wiki tree and object database that
/// keep growing, which dominates ingest wall clock. `retrieval` never
/// reads git history, so the harness runs its servers with this variable
/// set and the commits skipped. Read once at startup; nothing else may
/// read it, and no product path sets it.
fn benchmark_skip_wiki_checkpoints() -> bool {
    matches!(
        std::env::var("AI_MEMORY_EVAL_SKIP_WIKI_CHECKPOINTS").as_deref(),
        Ok("1") | Ok("true")
    )
}

async fn configure_embedder(
    config: &Config,
    store: &Store,
    wiki: Wiki,
    provider_health: &ProviderHealth,
) -> Result<(Wiki, Option<Arc<dyn Embedder>>)> {
    // M9 — pluggable embedder. Stored rows carry provider/model/dim so
    // query paths can ignore stale vectors after an embedding config change.
    let Some(cfg) = config.embedder_config()? else {
        info!(
            "AI_MEMORY_EMBEDDING_PROVIDER unset; vector search disabled (FTS5 + entity + graph active)"
        );
        return Ok((wiki, None));
    };
    if let Some(ignored) = config.ignored_embedding_model() {
        tracing::warn!(
            embedding_model = ignored,
            model = %cfg.model,
            "embedding_model is not a local model and embedding_provider is unset; \
             running the default local embedder with its default model. Set \
             embedding_provider to the provider that serves this model, or remove \
             embedding_model (docs/local-embeddings.md)"
        );
    }
    let provider_name = cfg.provider.name().to_string();
    let is_local = cfg.provider == ai_memory_llm::EmbedderChoice::Local;
    let model = cfg.model.clone();
    let dim = cfg.dim;
    let defaulted = cfg.defaulted;
    // The unset-provider default degrades to no embedder on any failure,
    // which would swallow reserve keys the operator listed (they can never
    // apply to the keyless local default). Refuse before the best-effort
    // paths below, including the background model fetch, can hide it.
    if defaulted && !config.embedding_fallback_api_key_envs.is_empty() {
        anyhow::bail!(
            "embedding_fallback_api_key_envs is set, but embedding_provider is unset, so \
             the keyless local default would run and ignore those keys; set \
             embedding_provider to the provider the keys belong to, or remove \
             embedding_fallback_api_key_envs"
        );
    }
    // Local embeddings: fetch the model once, checksum-pinned, before
    // the loader runs (docs/local-embeddings.md). Offline installs drop
    // the files into models/ by hand and never hit the network.
    if let Some((models_dir, spec)) = cfg.pending_local_download()? {
        if defaulted {
            // Best-effort default (docs/local-embeddings.md): never
            // block startup on a model download. Fetch in the
            // background; THIS boot runs without an embedder (the
            // pre-2.0 behaviour), the next start finds the files and
            // enables hybrid search. Offline hosts just log the warn.
            let models_dir = models_dir.to_path_buf();
            tokio::spawn(async move {
                tracing::info!(
                    dir = %models_dir.display(),
                    model = spec.id,
                    approx_mb = spec.approx_download_mb,
                    "fetching the default local embedding model in the \
                     background (~{} MB, one time); hybrid search enables \
                     on the next start",
                    spec.approx_download_mb
                );
                if let Err(e) = ai_memory_llm::fetch_model_for(&models_dir, spec).await {
                    tracing::warn!(
                        model = spec.id,
                        error = %e,
                        "default local embedding model fetch failed; running \
                         without an embedder. Set embedding_provider = \"none\" \
                         to opt out, or install offline per \
                         docs/local-embeddings.md"
                    );
                }
            });
            return Ok((wiki, None));
        }
        tracing::info!(
            dir = %models_dir.display(),
            model = spec.id,
            approx_mb = spec.approx_download_mb,
            "local embedding model not present; fetching (~{} MB, one time)",
            spec.approx_download_mb
        );
        ai_memory_llm::fetch_model_for(models_dir, spec)
            .await
            .context(
                "fetching the local embedding model (set up offline per \
                 docs/local-embeddings.md if this host has no network)",
            )?;
    }
    let embedder = match config.build_embedder_with_fallback_keys(cfg) {
        Ok(e) => e,
        Err(e) if defaulted => {
            tracing::warn!(
                error = %e,
                "default local embeddings unavailable (model load failed); \
                 continuing without an embedder"
            );
            return Ok((wiki, None));
        }
        Err(e) => return Err(e).context("building embedder from config"),
    };
    // Not `.model()`: the running triple must match what pages are
    // actually stored under, which a configured document prefix changes.
    // See `Embedder::model_identity`.
    let configured_model_identity = embedder.model_identity();
    warn_on_renamed_embedding_model(embedder.provider(), &configured_model_identity);
    relabel_renamed_embedding_model(
        store,
        embedder.provider(),
        &configured_model_identity,
        embedder.dim(),
    )
    .await;
    let mismatch = store
        .reader
        .embedding_meta_for_mismatch(
            embedder.provider().into(),
            configured_model_identity.clone(),
            embedder.dim(),
        )
        .await?;
    if !mismatch.is_empty() {
        // Mismatch handling applies to hybrid search (queries only load
        // rows matching the configured triple), not to process liveness.
        // Blocking startup made `embed --force` impossible because the
        // CLI is an HTTP client to this server.
        tracing::warn!(
            stored = ?mismatch,
            configured_provider = embedder.provider(),
            configured_model = %configured_model_identity,
            configured_dim = embedder.dim(),
            "stored embeddings use a different (provider, model, dim) than configured; \
             hybrid search ignores stale rows until pages are re-embedded — \
             run `ai-memory embed --force` (or wait for scheduled backfill)"
        );
    }
    info!(
        provider = embedder.provider(),
        model = embedder.model(),
        dim = embedder.dim(),
        "embedder enabled"
    );
    let embedder = provider_health.wrap_embedder(embedder, provider_name, model, dim);
    let embedder: Arc<dyn Embedder> = if is_local {
        // all-MiniLM inference parallelizes internally, so capacity bounds
        // concurrent calls rather than threads. Sizing from the CPU count
        // recovers the ingest throughput a single background document slot
        // lost (#1580) while keeping one slot query-reserved; see
        // `local_capacity` for the halve-and-clamp rationale.
        let cores = std::thread::available_parallelism()
            .map(|cores| cores.get())
            .unwrap_or(4);
        Arc::new(EmbeddingCapacity::new(embedder, local_capacity(cores))?)
    } else {
        embedder
    };
    // Outermost, so a cached document vector skips the capacity queue too.
    let embedder: Arc<dyn Embedder> = match eval_embedding_cache_dir() {
        Some(root) => {
            info!(
                root = %root.display(),
                "benchmark document-embedding cache enabled (eval harness only)"
            );
            Arc::new(EvalEmbeddingCache::new(embedder, &root))
        }
        None => embedder,
    };
    Ok((wiki.with_embedder(embedder.clone()), Some(embedder)))
}

/// Point an operator still configured with a retired embedding model name at
/// its successor. The provider keeps answering the old name, so nothing breaks
/// today; the switch is free because the next start relabels the vectors.
fn warn_on_renamed_embedding_model(provider: &str, model_identity: &str) {
    let Some(successor) =
        ai_memory_llm::google::renamed_embedding_model_successor(provider, model_identity)
    else {
        return;
    };
    tracing::warn!(
        configured_model = model_identity,
        successor,
        "the configured embedding model is deprecated: Google routes its requests to \
         the successor, which keeps the same embedding space. Set embedding_model to \
         the successor; the next start relabels the stored vectors without \
         re-embedding (https://aistudio.google.com/docs/models/gemini-embedding-2-preview)"
    );
}

/// Adopt vectors stored under a retired name of the configured model, when the
/// provider documents the rename as keeping the embedding space. Without this,
/// switching to the new name would make every stored vector stale and the
/// backfill would pay to re-embed the whole corpus into the same space.
///
/// Runs on every start, before the embedder reaches the wiki, the watcher or
/// the backfill, so a restored backup or a partly re-embedded store is
/// repaired the same way. A failure leaves the old labels in place, which the
/// mismatch warning that follows already explains, so it does not stop the
/// server.
async fn relabel_renamed_embedding_model(
    store: &Store,
    provider: &str,
    model_identity: &str,
    dim: u32,
) {
    let retired =
        ai_memory_llm::google::renamed_embedding_model_predecessors(provider, model_identity);
    if retired.is_empty() {
        return;
    }
    let relabeled = store
        .writer
        .relabel_embedding_model(
            provider.to_string(),
            retired.clone(),
            model_identity.to_string(),
            dim,
        )
        .await;
    match relabeled {
        Ok(0) => {}
        Ok(count) => info!(
            count,
            from = ?retired,
            to = model_identity,
            dim,
            "relabeled stored embeddings to the renamed model; the provider documents \
             the same embedding space, so nothing is re-embedded"
        ),
        Err(error) => tracing::warn!(
            error = %error,
            from = ?retired,
            to = model_identity,
            "relabeling stored embeddings to the renamed model failed; they stay \
             stale until re-embedded"
        ),
    }
}

fn start_watcher(args: &ServeArgs, wiki: &Wiki) -> Result<Option<WatcherHandle>> {
    if args.no_watcher {
        info!("watcher disabled by --no-watcher");
        return Ok(None);
    }
    info!(
        root = %wiki.root().display(),
        workspace = %args.workspace,
        project = %args.project,
        "starting wiki watcher",
    );
    Ok(Some(WatcherHandle::start(wiki.clone())?))
}

async fn ensure_local_reranker_fetched(config: &Config) -> Result<()> {
    if config.reranker_choice()? != Some(RerankerBackend::Local) {
        return Ok(());
    }
    let models_dir = config.data_dir.join("models");
    if !ai_memory_llm::local_rerank_model_present(&models_dir) {
        info!(
            dir = %models_dir.display(),
            model = ai_memory_llm::LOCAL_RERANK_MODEL,
            approx_mb = ai_memory_llm::LOCAL_RERANK_APPROX_DOWNLOAD_MB,
            "local reranker model not present; fetching (~{} MB, one time)",
            ai_memory_llm::LOCAL_RERANK_APPROX_DOWNLOAD_MB,
        );
        ai_memory_llm::fetch_local_rerank_model(&models_dir)
            .await
            .context(
                "fetching the local reranker model (hindsight-ai/hs-rerank-1); \
                 download its pinned files into <data_dir>/models/hs-rerank-1/ \
                 manually on an offline host",
            )?;
    }
    Ok(())
}

fn configure_consolidator(
    config: &Config,
    mut server: AiMemoryServer,
    store: &Store,
    wiki: &Wiki,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    provider_health: &ProviderHealth,
) -> Result<ConsolidatorSetup> {
    let reranker_backend = config.reranker_choice()?;
    let providers = config
        .llm_providers()
        .context("building LLM provider chains from config")?;
    let retry_hint = providers
        .default
        .as_ref()
        .map(|llm| llm_retry_hint(llm.name(), llm.model()));
    let llm_scheduler = ai_memory_llm::LlmSlotScheduler::new(ai_memory_llm::LlmSchedulerConfig {
        max_concurrent: config.llm_max_concurrent,
        max_background_per_project: config.llm_max_background_per_project,
    });
    let providers =
        provider_health.wrap_llm_providers_scheduled(providers, retry_hint, llm_scheduler.clone());
    server = server.with_llm_providers(providers.clone());

    let consolidator = providers.get(LlmWorkload::Consolidation).map(|llm| {
        info!(
            provider = llm.name(),
            model = llm.model(),
            max_input_tokens = config.consolidation.max_input_tokens,
            max_output_tokens = config.consolidation.max_output_tokens,
            verbatim_residue = config.consolidation.verbatim_residue,
            "memory_consolidate + PreCompact LLM checkpointing enabled",
        );
        Arc::new(
            Consolidator::new(
                store.reader.clone(),
                store.writer.clone(),
                wiki.clone(),
                llm.clone(),
                workspace_id,
                project_id,
            )
            .with_per_user_slots(config.slots.per_user)
            .with_verbatim_residue(config.consolidation.verbatim_residue)
            .with_output_language(config.consolidation.output_language.clone())
            .with_prompt_limits(
                config.consolidation.max_input_tokens,
                config.consolidation.max_output_tokens,
                config.consolidation.input_token_safety_margin,
            )
            .with_chunking(
                config.consolidation.chunk_input_tokens,
                config.consolidation.input_token_safety_margin,
            ),
        )
    });
    if let Some(consolidator) = &consolidator {
        server = server.with_consolidator(wiki.clone(), consolidator.clone());
    }
    let rerank_endpoint = match reranker_backend {
        Some(
            RerankerBackend::RerankApi
            | RerankerBackend::DecisionsChoice
            | RerankerBackend::GeminiDecisions,
        ) => config.rerank_endpoint()?,
        _ => {
            if config.rerank_endpoint.is_set() {
                tracing::warn!(
                    "[rerank_endpoint] is set but reranker is not `rerank-api`, \
                     `decisions-choice`, or `gemini-decisions`; it is ignored"
                );
            }
            None
        }
    };
    if config.rerank_llm_format != ai_memory_llm::LlmRerankFormat::default()
        && reranker_backend != Some(RerankerBackend::Llm)
    {
        tracing::warn!("rerank_llm_format is set but reranker is not `llm`; it is ignored");
    }
    if config.gemini_decisions_model.is_some() {
        if reranker_backend != Some(RerankerBackend::GeminiDecisions) {
            tracing::warn!(
                "gemini_decisions_model is set but reranker is not `gemini-decisions`; it is ignored"
            );
        } else if rerank_endpoint.is_some() {
            tracing::warn!(
                "gemini_decisions_model is set but [rerank_endpoint] is configured; \
                 rerank_endpoint.model is sent instead and gemini_decisions_model is ignored"
            );
        }
    }
    if !config.gemini_decisions_fallback_api_key_envs.is_empty()
        && reranker_backend != Some(RerankerBackend::GeminiDecisions)
    {
        tracing::warn!(
            "gemini_decisions_fallback_api_key_envs is set but reranker is not `gemini-decisions`; it is ignored"
        );
    }
    // Only these two backends read past the 600-byte snippet budget. Every
    // other one would truncate a body prefix back to 600 bytes, so it would
    // judge the page's opening instead of the FTS window around the match.
    let body_candidates = matches!(
        reranker_backend,
        Some(RerankerBackend::Llm | RerankerBackend::RerankApi)
    );
    if config.rerank_candidate_chars.is_some() && reranker_backend.is_some() && !body_candidates {
        tracing::warn!(
            "rerank_candidate_chars is set but the selected reranker is not `llm` or `rerank-api`; it is ignored"
        );
    }
    if let Some(backend) = reranker_backend {
        let reranker: Arc<dyn ai_memory_llm::Reranker> = match (backend, rerank_endpoint) {
            (RerankerBackend::Llm, _) => {
                let llm = providers.get(LlmWorkload::Rerank).context(
                    "AI_MEMORY_RERANKER=llm requires AI_MEMORY_LLM_PROVIDER or an llm.rerank provider",
                )?;
                Arc::new(
                    ai_memory_llm::LlmReranker::new(llm.clone())
                        .with_format(config.rerank_llm_format)
                        .with_candidate_chars(config.rerank_candidate_chars),
                )
            }
            (RerankerBackend::DecisionsChoice, Some(endpoint)) => {
                let adapter = ai_memory_llm::DecisionsReranker::gateway(
                    endpoint.auth,
                    endpoint.model,
                    &endpoint.url,
                )
                .context(
                    "AI_MEMORY_RERANKER=decisions-choice with [rerank_endpoint] needs an https \
                     url (or http to a loopback IP) and, for a non-loopback url, \
                     rerank_endpoint.api_key_env",
                )?
                .with_timeout_secs(config.rerank_timeout_secs)
                .with_health(provider_health.clone())
                .with_scheduler(llm_scheduler.clone());
                provider_health.set_scheduler(llm_scheduler);
                Arc::new(adapter)
            }
            (RerankerBackend::RerankApi, Some(endpoint)) => {
                let adapter = ai_memory_llm::RerankApiReranker::new(
                    endpoint.auth,
                    &endpoint.url,
                    endpoint.model,
                )
                .context(
                    "AI_MEMORY_RERANKER=rerank-api needs an https rerank_endpoint.url (or http \
                     to a loopback IP) and, for a non-loopback url, rerank_endpoint.api_key_env",
                )?
                .with_timeout_secs(config.rerank_timeout_secs)
                .with_health(provider_health.clone())
                .with_scheduler(llm_scheduler.clone())
                .with_candidate_chars(config.rerank_candidate_chars);
                provider_health.set_scheduler(llm_scheduler);
                Arc::new(adapter)
            }
            (RerankerBackend::RerankApi, None) => anyhow::bail!(
                "AI_MEMORY_RERANKER=rerank-api requires [rerank_endpoint] with url and model \
                 (and api_key_env for a non-loopback url); no endpoint or key is inferred"
            ),
            (RerankerBackend::DecisionsChoice, None) => {
                let key = config
                    .provider_api_key(ProviderChoice::OpenAi)
                    .filter(|key| !key.expose_secret().trim().is_empty());
                let model = config
                    .llm_model
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                let (Some(key), Some(model)) = (key, model) else {
                    anyhow::bail!(
                        "AI_MEMORY_RERANKER=decisions-choice requires OPENAI_API_KEY and llm_model"
                    );
                };
                let auth = ProviderAuth::required_api_key_from_env("OPENAI_API_KEY", Some(key));
                let mut adapter = ai_memory_llm::DecisionsReranker::new(auth, model)?
                    .with_timeout_secs(config.rerank_timeout_secs)
                    .with_health(provider_health.clone())
                    .with_scheduler(llm_scheduler.clone());
                provider_health.set_scheduler(llm_scheduler);
                if let Some(base_url) = config
                    .llm_base_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    adapter = adapter.with_base_url(base_url);
                }
                Arc::new(adapter)
            }
            (RerankerBackend::GeminiDecisions, Some(endpoint)) => {
                let adapter = ai_memory_llm::GeminiDecisionsReranker::gateway(
                    endpoint.auth,
                    endpoint.model,
                    &endpoint.url,
                )
                .context(
                    "AI_MEMORY_RERANKER=gemini-decisions with [rerank_endpoint] needs an https \
                     url (or http to a loopback IP) and, for a non-loopback url, \
                     rerank_endpoint.api_key_env",
                )?
                .with_fallback_api_keys(
                    config.gemini_decisions_fallback_api_keys()?,
                    Duration::from_secs(config.llm_quota_cooldown_secs),
                )?
                .with_timeout_secs(config.rerank_timeout_secs)
                .with_health(provider_health.clone())
                .with_scheduler(llm_scheduler.clone());
                provider_health.set_scheduler(llm_scheduler);
                Arc::new(adapter)
            }
            (RerankerBackend::GeminiDecisions, None) => {
                let key = config
                    .provider_api_key(ProviderChoice::Gemini)
                    .filter(|key| !key.expose_secret().trim().is_empty());
                let Some(key) = key else {
                    anyhow::bail!(
                        "AI_MEMORY_RERANKER=gemini-decisions requires GEMINI_API_KEY or GOOGLE_API_KEY"
                    );
                };
                let auth = ProviderAuth::required_api_key_from_env(
                    "GEMINI_API_KEY or GOOGLE_API_KEY",
                    Some(key),
                );
                let adapter = ai_memory_llm::GeminiDecisionsReranker::new(
                    auth,
                    config
                        .gemini_decisions_model
                        .as_deref()
                        .unwrap_or(ai_memory_llm::GEMINI_DECISIONS_DEFAULT_MODEL),
                )?
                .with_fallback_api_keys(
                    config.gemini_decisions_fallback_api_keys()?,
                    Duration::from_secs(config.llm_quota_cooldown_secs),
                )?
                .with_timeout_secs(config.rerank_timeout_secs)
                .with_health(provider_health.clone())
                .with_scheduler(llm_scheduler.clone());
                provider_health.set_scheduler(llm_scheduler);
                Arc::new(adapter)
            }
            (RerankerBackend::Local, _) => {
                let models_dir = config.data_dir.join("models");
                let reranker = ai_memory_llm::LocalReranker::load(&models_dir)
                    .context("loading local cross-encoder reranker (hindsight-ai/hs-rerank-1)")?
                    .with_health(provider_health.clone());
                Arc::new(reranker)
            }
        };
        info!(
            provider = reranker.name(),
            model = reranker.model(),
            timeout_secs = config.rerank_timeout_secs,
            overfetch = config.rerank_overfetch,
            "project/scopes memory_query reranking enabled",
        );
        let stage = ai_memory_llm::RerankStage::new(reranker)
            .with_timeout(std::time::Duration::from_secs(config.rerank_timeout_secs))
            .with_overfetch(config.rerank_overfetch)
            .with_candidate_chars(config.rerank_candidate_chars.filter(|_| body_candidates))
            .with_candidate_window(config.rerank_candidate_window && body_candidates);
        server = server.with_rerank_stage(stage);
    }
    Ok(ConsolidatorSetup {
        server,
        consolidator,
        llm_providers: providers,
    })
}

/// What the web health page reads from this process: the writer queue,
/// and the hook spool and recovery journal under this server's data
/// directory (a hook client on another machine spools there, not here).
struct ServeHealthProbe {
    writer: ai_memory_store::WriterHandle,
    data_dir: std::path::PathBuf,
}

impl ai_memory_web::health::HealthProbe for ServeHealthProbe {
    fn process_state(&self) -> ai_memory_web::health::ProcessState {
        use ai_memory_web::health::{JournalState, ProcessState, SpoolState};
        let spool = super::hook_spool::spool_health(&super::hook_spool::spool_dir(&self.data_dir));
        let (pending, degraded, finish_failed, error) =
            super::recovery::journal_summary(&self.data_dir);
        ProcessState {
            write_queue: Some(self.writer.queue_depth()),
            spool: Some(SpoolState {
                pending: spool.pending,
                oldest_age_ms: spool.oldest_age_ms,
                retries_total: spool.retries_total,
                capacity: spool.capacity,
            }),
            journal: Some(JournalState {
                pending,
                degraded,
                finish_failed,
                unreadable: error.is_some(),
            }),
        }
    }
}

/// Validate a list of CORS origins before the server binds.
///
/// Rules match the spec: wildcard + credentials is forbidden, each entry
/// must carry a scheme, and trailing slashes are rejected (they do not
/// match browser origins which never carry a trailing slash).
pub fn validate_cors_origins(origins: &[String]) -> Result<()> {
    for origin in origins {
        if origin == "*" {
            anyhow::bail!(
                "CORS origin `*` is not allowed: the CORS spec forbids credentials \
                 with a wildcard origin. Use explicit origins such as \
                 https://app.example.com"
            );
        }
        if !origin.starts_with("http://") && !origin.starts_with("https://") {
            anyhow::bail!(
                "CORS origin `{origin}` is missing a scheme. Each entry must start \
                 with http:// or https://"
            );
        }
        if origin.ends_with('/') {
            anyhow::bail!(
                "CORS origin `{origin}` has a trailing slash. Browser origins \
                 never carry a trailing slash — use `{}` instead",
                origin.trim_end_matches('/')
            );
        }
    }
    Ok(())
}

/// Merge config-file origins with CLI flag origins, preserving order and
/// deduplicating (config entries appear first).
fn merge_cors_origins(from_config: &[String], from_cli: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut merged = Vec::new();
    for origin in from_config.iter().chain(from_cli.iter()) {
        if seen.insert(origin.clone()) {
            merged.push(origin.clone());
        }
    }
    merged
}

fn validate_web_ui_args(enable_web: bool, web_ui_dir: Option<&Path>) -> Result<()> {
    if web_ui_dir.is_some() && !enable_web {
        anyhow::bail!("--web-ui-dir requires --enable-web");
    }

    if let Some(dir) = web_ui_dir {
        if !dir.is_dir() {
            anyhow::bail!("--web-ui-dir is not a directory: {}", dir.display());
        }
        if !dir.join("index.html").is_file() {
            anyhow::bail!("--web-ui-dir is missing index.html: {}", dir.display());
        }
    }

    Ok(())
}

/// What to run when the server's provider call failed.
///
/// The probe runs *on the server* (`--server`): a client-side `llm-test`
/// builds its provider from the caller's environment, and when the server runs
/// in a container or on another host the keys exist only there, so the hint
/// answered "no API key" or a provider 400 while the server was healthy
/// (#1639). `provider`/`model` are still named, so the report is readable
/// without opening the config.
fn llm_retry_hint(provider: &str, model: &str) -> String {
    format!("ai-memory llm-test --server   # server provider: {provider} / {model}")
}

/// Liveness probe for process supervisors.
///
/// Unauthenticated on purpose: launchd, systemd and `HEALTHCHECK` have no
/// bearer token, and the answer ("this process is listening") is already
/// observable by connecting to the port. It reads nothing and reports no
/// store, provider or auth state.
///
/// Without it the only live signal is `GET /mcp` answering 405, which is an
/// accident of method routing rather than a contract a supervisor can rely on.
fn healthz_router() -> axum::Router {
    axum::Router::new().route(
        "/healthz",
        axum::routing::get(|| async { axum::Json(serde_json::json!({ "status": "ok" })) }),
    )
}

fn apply_host_layer(router: axum::Router, allowed_hosts: Vec<String>) -> axum::Router {
    router.layer(axum::middleware::from_fn_with_state(
        Arc::new(allowed_hosts),
        require_allowed_host,
    ))
}

/// Put the Host guard and the base path around `router`, adding the OAuth
/// routes when `oauth` is set (`--enable-oauth`).
///
/// The token endpoint and the sign-in page join before the guard, so they sit
/// under the base path like every other route. The authorization engine is
/// never merged: the page reaches it in-process, so it has no URL. The
/// `.well-known` documents go on the host root, outside the nest, because RFC
/// 8414 and RFC 9728 insert the well-known segment before the issuer path;
/// they get a Host guard of their own.
fn mount_host_guarded(
    router: axum::Router,
    base_path: &str,
    allowed_hosts: &[String],
    oauth: Option<&OAuthState>,
) -> axum::Router {
    let router = match oauth {
        Some(state) => {
            router
                .merge(token_router(state.clone()))
                .merge(ai_memory_web::oauth::router(
                    base_path,
                    engine_router(state.clone()),
                ))
        }
        None => router,
    };
    let router = apply_host_layer(router, allowed_hosts.to_vec());
    // Host the entire surface under the configured base path. Empty
    // base = root (unchanged). The auth/host layers are already
    // attached to `router`, so they run for every nested route.
    let router = if base_path.is_empty() {
        router
    } else {
        axum::Router::new().nest(base_path, router)
    };
    match oauth {
        Some(state) => router.merge(apply_host_layer(
            well_known_router(state.clone()),
            allowed_hosts.to_vec(),
        )),
        None => router,
    }
}

async fn require_allowed_host(
    State(allowed_hosts): State<Arc<Vec<String>>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let Some(host) = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
    else {
        return (StatusCode::BAD_REQUEST, "missing Host header\n").into_response();
    };
    if host_allowed(host, &allowed_hosts) {
        return next.run(req).await;
    }
    tracing::warn!(host, allowed = ?allowed_hosts, "rejected request with disallowed Host header");
    (StatusCode::FORBIDDEN, "forbidden host\n").into_response()
}

/// Layer the dual-auth web surfaces (`/api/v1` and the builtin wiki) the way
/// `serve` mounts them. Dual auth is innermost; the HTML login redirect wraps
/// it so it sees the auth answers; the operator's `/api/v1` CORS policy is
/// outermost, because a browser sends its CORS preflight without credentials
/// and auth in front of the policy refused every one with 401.
fn layer_protected_web(
    protected: axum::Router,
    auth_state: Arc<AuthState>,
    html_auth: Arc<HtmlAuthRedirectConfig>,
    api_cors: Option<ai_memory_web::ApiCors>,
) -> axum::Router {
    let router = protected
        .layer(axum::middleware::from_fn_with_state(
            auth_state,
            require_dual_auth,
        ))
        .layer(axum::middleware::from_fn_with_state(
            html_auth,
            html_auth_redirect_mw,
        ));
    match api_cors {
        Some(cors) => router.layer(axum::middleware::from_fn_with_state(
            cors,
            ai_memory_web::api_cors_mw,
        )),
        None => router,
    }
}

/// Refuse browser requests from a foreign page on a server with no credential
/// gate.
///
/// With auth off, the machine and admin routes trust whoever can reach the
/// port, and a page in the operator's browser can reach `127.0.0.1`. Browsers
/// send `GET` and body-less `POST` cross-origin without a preflight, and the
/// JSON extractors cannot refuse a request that has no body: `GET /handoff`
/// claims the single-use baton, `POST /admin/profile/rebuild` runs a profile
/// pass. Hooks, the CLI and MCP clients never send `Origin` or
/// `Sec-Fetch-Site`; the built-in web UI's same-origin calls into `/admin`
/// pass. With auth on, the bearer token (which a foreign page cannot attach)
/// and the session CSRF token are the gate instead.
///
/// The same layer also refuses any browser request whose `Sec-Fetch-Dest` is
/// not `empty`. Script `fetch()`/XHR, which is how the web UI calls `/admin`,
/// sends `empty`; images, navigations, link clicks, iframes and form posts
/// send another destination. That keeps a link or image stored in a page, or
/// a link opened from another application, off these routes even when the
/// browser labels it `same-origin` or `none`. Non-browser clients send no
/// fetch metadata and are unaffected.
///
/// Both checks rely on fetch metadata, which browsers send only to
/// potentially trustworthy origins: loopback names and addresses, and HTTPS.
/// A server reached over plain HTTP through a LAN address or another allowed
/// host name gets an `<img>` request with neither fetch metadata nor `Origin`.
/// For that case the session-start handoff fetch, the one state-changing `GET`
/// on these routes, must also carry [`CLIENT_MARKER_HEADER`], which a page
/// cannot add without a preflight these routes never answer. A request that
/// carries a proxy's forwarding header counts as non-loopback even when the
/// proxy rewrote `Host` to a loopback address. Loopback hosts
/// keep working without it, so hook scripts staged before the header existed
/// still deliver handoffs on a default install. `POST`s need no marker: a
/// browser sends `Origin` on every cross-origin `POST`, metadata or not.
fn refuse_cross_origin_browser_requests(router: axum::Router, auth_enabled: bool) -> axum::Router {
    if auth_enabled {
        return router;
    }
    router.layer(axum::middleware::from_fn(require_same_origin_browser))
}

/// Body of the 403 a handoff fetch without [`CLIENT_MARKER_HEADER`] gets. It
/// reaches an operator through a hook staged before the header existed, so it
/// names both ways out.
const CLIENT_MARKER_REFUSAL: &str = "handoff fetch refused: this server has no bearer token and \
     was reached through a non-loopback host name or a proxy, so it accepts the handoff fetch only from \
     current ai-memory hooks; re-stage them with `ai-memory install-hooks` (or `ai-memory \
     upgrade`), or configure AI_MEMORY_AUTH_TOKEN\n";

async fn require_same_origin_browser(req: Request<Body>, next: Next) -> Response {
    let headers = req.headers();
    if is_cross_origin_browser_request(headers) || is_non_script_browser_request(headers) {
        // Any page the operator opens can trigger this at will, so it stays
        // out of the default log level.
        tracing::debug!(
            path = req.uri().path(),
            origin = ?headers.get(header::ORIGIN),
            dest = ?headers.get("sec-fetch-dest"),
            "rejected browser request to an unauthenticated server"
        );
        return (StatusCode::FORBIDDEN, "browser request refused\n").into_response();
    }
    if handoff_fetch_lacks_client_marker(req.method(), req.uri().path(), headers) {
        tracing::debug!(
            host = ?headers.get(header::HOST),
            "rejected handoff fetch without the client marker on a non-loopback host"
        );
        return (StatusCode::FORBIDDEN, CLIENT_MARKER_REFUSAL).into_response();
    }
    next.run(req).await
}

/// Whether this is a handoff fetch (`GET`, or `HEAD`, which axum routes to the
/// same handler) without [`CLIENT_MARKER_HEADER`] on a host where a browser
/// sends no fetch metadata, or through a forwarding proxy. The path is the one inside any `--base-path`
/// mount, which strips its prefix before this layer runs.
fn handoff_fetch_lacks_client_marker(
    method: &axum::http::Method,
    path: &str,
    headers: &axum::http::HeaderMap,
) -> bool {
    if path != "/handoff" || !matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD)
    {
        return false;
    }
    if headers
        .get(CLIENT_MARKER_HEADER)
        .is_some_and(|value| !value.as_bytes().is_empty())
    {
        return false;
    }
    // A plain-HTTP reverse proxy can rewrite `Host` to the loopback address
    // it forwards to, while the browser behind it saw a non-loopback origin
    // and so sent no fetch metadata. Such a request is not a loopback one.
    // First-party clients talk to the server directly and send none of these.
    let proxied = PROXY_HEADERS.iter().any(|name| headers.contains_key(*name));
    proxied
        || !headers
            .get(header::HOST)
            .and_then(|host| host.to_str().ok())
            .is_some_and(is_loopback_host)
}

/// Headers a forwarding proxy adds; any of them means the `Host` a request
/// carries may not be the one the browser addressed.
/// CDNs and load balancers name the client in their own headers
/// (`CF-Connecting-IP`, `True-Client-IP`, `X-Client-IP`), and some add only
/// the scheme, server or port they forwarded (`X-Forwarded-Proto`, …).
const PROXY_HEADERS: [&str; 12] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-forwarded-server",
    "x-forwarded-port",
    "x-original-forwarded-for",
    "x-real-ip",
    "x-client-ip",
    "cf-connecting-ip",
    "true-client-ip",
    "via",
];

/// Whether a browser treats this `Host` as a potentially trustworthy origin
/// and so sends fetch metadata to it over plain HTTP: `localhost`, a
/// `*.localhost` name, `127.0.0.0/8` or `[::1]`. Anything else, including a
/// LAN address, `0.0.0.0` or `host.docker.internal`, is not.
fn is_loopback_host(host: &str) -> bool {
    let name = host_without_port(host).to_ascii_lowercase();
    name == "localhost"
        || name
            .strip_suffix(".localhost")
            .is_some_and(|label| !label.is_empty())
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Whether a browser marks this request as issued by a page of another origin.
///
/// `Sec-Fetch-Site` is computed by the browser and decides when present. A
/// browser too old to send it still sends `Origin` on every cross-origin
/// `POST`, so that falls back to comparing `Origin` with `Host`; `Origin: null`
/// (sandboxed frames, some redirects) never matches.
fn is_cross_origin_browser_request(headers: &axum::http::HeaderMap) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        return !matches!(site.to_str(), Ok("same-origin" | "none"));
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return false;
    };
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    let authority = origin
        .to_str()
        .ok()
        .and_then(|origin| origin.split_once("://"))
        .map(|(_, authority)| authority);
    match (authority, host) {
        (Some(authority), Some(host)) => !authority.eq_ignore_ascii_case(host),
        _ => true,
    }
}

/// Whether a browser says this request was not issued by script `fetch()` or
/// XHR (`Sec-Fetch-Dest` other than `empty`). A value that is not valid UTF-8
/// is refused; an absent header leaves the decision to the origin check.
fn is_non_script_browser_request(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("sec-fetch-dest")
        .is_some_and(|dest| !dest.to_str().is_ok_and(|d| d.eq_ignore_ascii_case("empty")))
}

fn host_allowed(host: &str, allowed_hosts: &[String]) -> bool {
    allowed_hosts.iter().any(|allowed| {
        host.eq_ignore_ascii_case(allowed) || host_without_port(host).eq_ignore_ascii_case(allowed)
    })
}

/// Seed the read-side active-project fallback from the most recently active
/// project already on disk.
///
/// The pointer lives only in process memory, so restarting the daemon
/// mid-session drops it. An unscoped read then resolves through the baked
/// default scope and answers zero counts for a project holding thousands of
/// observations — through the SUCCESS path, with nothing in the log, so
/// neither the agent nor the operator can tell it apart from a genuinely
/// empty project (#678). Failing such a read closed is not the fix: a keyed
/// miss is also the normal shape of the pre-publish window (hooks are
/// fire-and-forget) and of TTL/cap eviction, both of which must keep
/// degrading gracefully.
///
/// So make the degraded answer a real one. The seed lands in a slot only READS
/// consult: a keyed hit still wins, an unscoped write from an unrecognized
/// caller still fails closed rather than being attributed to a reconstructed
/// project, and the first hook event publishes straight over it. The recency
/// bound is the pointer's own per-key TTL: activity older than that would have
/// aged out of a live pointer anyway. Non-fatal — a server that cannot read
/// this starts exactly as it does today.
async fn seed_active_project_fallback(reader: &ReaderPool, active_project: &ActiveProject) {
    if active_project.get().is_some() {
        return;
    }
    let ttl_us = i64::try_from(active_project.per_key_ttl().as_micros()).unwrap_or(i64::MAX);
    let since = jiff::Timestamp::now()
        .as_microsecond()
        .saturating_sub(ttl_us);
    match reader.most_recently_active_scope(since).await {
        Ok(Some((workspace_id, project_id))) => {
            active_project.seed_read_fallback(workspace_id, project_id);
            let workspace = reader
                .workspace_name_by_id(workspace_id)
                .await
                .ok()
                .flatten();
            let project = reader
                .project_name_by_id(workspace_id, project_id)
                .await
                .ok()
                .flatten();
            info!(
                workspace = workspace.as_deref().unwrap_or("<unknown>"),
                project = project.as_deref().unwrap_or("<unknown>"),
                "seeded active-project fallback from the last recorded activity"
            );
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(error = %e, "active-project fallback seed skipped (non-fatal)");
        }
    }
}

/// How a wiki baseline-checkpoint attempt should be surfaced at startup.
/// Extracted from the logging call so the owner-vs-other classification is
/// unit-testable without standing up a server: a real LocalSystem-service
/// owner failure needs a native Windows box, which is out of scope here.
#[derive(Debug, PartialEq, Eq)]
enum BaselineCheckpointLog {
    /// A checkpoint commit was created (INFO).
    Created,
    /// Nothing to commit (silent).
    Clean,
    /// libgit2 refused on its ownership guard — actionable, logged at ERROR.
    OwnerFailure,
    /// Any other failure — non-fatal, logged at WARN as before.
    OtherFailure,
}

fn classify_baseline_checkpoint<T>(result: &WikiResult<Option<T>>) -> BaselineCheckpointLog {
    match result {
        Ok(Some(_)) => BaselineCheckpointLog::Created,
        Ok(None) => BaselineCheckpointLog::Clean,
        Err(WikiError::GitOwner(_)) => BaselineCheckpointLog::OwnerFailure,
        Err(_) => BaselineCheckpointLog::OtherFailure,
    }
}

fn host_without_port(host: &str) -> &str {
    if let Some(rest) = host.strip_prefix('[')
        && let Some((inside, _)) = rest.split_once(']')
    {
        return inside;
    }
    match host.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') && port.chars().all(|c| c.is_ascii_digit()) => {
            name
        }
        _ => host,
    }
}

#[cfg(test)]
mod decisions_choice_tests;

#[cfg(test)]
mod tests {
    /// The retry hint must name the probe that runs where the keys are (#1639):
    /// a client-side `llm-test` builds its provider from the caller's
    /// environment, which is the wrong one for a container or a remote server.
    #[test]
    fn the_retry_hint_probes_the_server_not_the_clients_environment() {
        let hint = super::llm_retry_hint("anthropic", "claude-haiku-4-5");
        assert!(
            hint.starts_with("ai-memory llm-test --server"),
            "the hint must run the probe on the server: {hint}"
        );
        assert!(
            !hint.contains("--provider") && !hint.contains("--api-key"),
            "the server-side probe takes no client-side provider flags: {hint}"
        );
        assert!(
            hint.contains("anthropic") && hint.contains("claude-haiku-4-5"),
            "the hint must still name what failed: {hint}"
        );
    }

    /// The boot warning fires only when this boot's pre-open snapshot took
    /// no package AND the schema still needs a migration: a fresh install
    /// never warns, an up-to-date store never warns, and a package taken
    /// this boot (the 1.x→2.0 path) covers the migration.
    #[test]
    fn the_pre_migration_backup_warning_fires_only_on_a_pending_schema_without_a_package() {
        use ai_memory_store::SchemaStatus;
        let target = 99_i32;
        let pending = SchemaStatus {
            current: 50,
            target,
        };
        let current = SchemaStatus {
            current: target,
            target,
        };
        assert!(
            pending.has_pending_migrations(),
            "a pending schema with no package this boot must warn"
        );
        assert!(!current.has_pending_migrations());
        assert!(
            !SchemaStatus {
                current: target + 1,
                target,
            }
            .has_pending_migrations()
        );
    }

    /// The boot warning reaches an operator in the configured language, with
    /// both schema versions kept verbatim.
    #[test]
    fn the_pre_migration_backup_warning_is_localized() {
        use ai_memory_core::i18n::{Language, Localizer};
        use ai_memory_store::SchemaStatus;
        let mut out = Vec::new();
        emit_migration_backup_warning(
            &mut out,
            &Localizer::new(Language::PortugueseBrazil),
            &SchemaStatus {
                current: 50,
                target: 99,
            },
        );
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("prestes a migrar o esquema"), "{text}");
        assert!(text.contains("esquema atual 50"), "{text}");
        assert!(text.contains("esquema destino 99"), "{text}");
    }

    #[cfg(feature = "management-ui")]
    #[tokio::test]
    async fn management_ui_rejects_invalid_mounts_before_opening_the_store() {
        use clap::Parser;
        let tmp = tempfile::tempdir().unwrap();
        let config = crate::config::Config {
            data_dir: tmp.path().join("unopened"),
            ..Default::default()
        };
        for args in [
            vec!["ai-memory", "serve", "--enable-management-ui"],
            vec![
                "ai-memory",
                "serve",
                "--transport",
                "http",
                "--enable-management-ui",
                "--enable-web",
                "--web-slug",
                "/manage/",
            ],
        ] {
            let parsed = crate::cli::Cli::try_parse_from(args).unwrap();
            let crate::cli::Command::Serve(args) = parsed.command else {
                panic!("serve")
            };
            let error = super::run(&config, args).await.unwrap_err();
            assert!(
                error.to_string().contains("--transport http")
                    || error.to_string().contains("reserves /manage")
            );
            assert!(!config.data_dir.exists());
        }
    }

    use super::*;
    use ai_memory_core::{
        AgentKind, ApiCredentialId, NewObservation, NewSession, NewUser, ObservationKind, PagePath,
        Sanitized, Sanitizer, SessionId, Tier,
    };
    use ai_memory_llm::{ChatRequest, ChatResponse, LlmError, LlmResult, SyntheticEmbedder};
    use ai_memory_web::split_web_routers;
    use ai_memory_wiki::WritePageRequest;
    use axum::http::Request;
    use secrecy::SecretString;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;
    use tower::ServiceExt;

    /// The shutdown close queues behind whatever the writer is running, so the
    /// deadline is what keeps a stuck query from turning a stop back into a
    /// SIGKILL. The writer is made busy for real: another connection holds the
    /// write lock, so the writer's next command (the close itself, or the
    /// write queued before it) waits in SQLite's 5s busy handler.
    #[tokio::test]
    async fn close_store_returns_within_its_grace_while_the_writer_is_busy() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let blocker = rusqlite::Connection::open(store.db_path()).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        let writer = store.writer.clone();
        let queued = tokio::spawn(async move { writer.get_or_create_workspace("blocked").await });

        let started = std::time::Instant::now();
        let closed = close_store_within(&store, Duration::from_millis(200)).await;
        let elapsed = started.elapsed();

        // Let the writer go before asserting, so a failure does not leave it
        // parked for the rest of its busy timeout.
        blocker.execute_batch("ROLLBACK").unwrap();
        let _ = queued.await;
        assert!(!closed, "the close cannot finish while the writer is stuck");
        assert!(
            elapsed < Duration::from_secs(3),
            "close_store waited {elapsed:?} for a stuck writer instead of giving up"
        );
    }

    /// An owner-check failure of the startup wiki baseline checkpoint must be
    /// classified as an ERROR-worthy `OwnerFailure`, not the WARN-only
    /// `OtherFailure` that hid it before (#872). A generic error stays
    /// `OtherFailure`, and the success/clean cases are unchanged — this is the
    /// seam that decides the log level, so it bites here.
    ///
    /// A full native-Windows LocalSystem-service repro (the environment that
    /// actually raises `code=Owner`) is out of scope; this covers the mapping
    /// from `WikiError::GitOwner` to the ERROR branch.
    #[test]
    fn owner_failure_baseline_checkpoint_is_error_not_warn() {
        let owner: WikiResult<Option<()>> = Err(WikiError::GitOwner("not owned".into()));
        assert_eq!(
            classify_baseline_checkpoint(&owner),
            BaselineCheckpointLog::OwnerFailure,
            "owner-check failure must be surfaced at ERROR, not buried in a WARN"
        );

        let other: WikiResult<Option<()>> = Err(WikiError::Io(std::io::Error::other("disk gone")));
        assert_eq!(
            classify_baseline_checkpoint(&other),
            BaselineCheckpointLog::OtherFailure,
            "a non-owner failure stays a non-fatal WARN"
        );

        assert_eq!(
            classify_baseline_checkpoint(&Ok::<_, WikiError>(Some(()))),
            BaselineCheckpointLog::Created
        );
        assert_eq!(
            classify_baseline_checkpoint(&Ok::<Option<()>, WikiError>(None)),
            BaselineCheckpointLog::Clean
        );
    }

    async fn wait_for_maintenance_success(
        store: &Store,
        job: ai_memory_store::MaintenanceJob,
    ) -> i64 {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(last_success) = store
                .reader
                .maintenance_job_last_success(job)
                .await
                .unwrap()
            {
                return last_success;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "maintenance writer did not persist successful completion"
            );
            tokio::task::yield_now().await;
        }
    }

    /// Assert `acquire_serve_lock` returned a real held lock, panicking with
    /// the concrete cause otherwise. The bare `.unwrap()...is_some()` collapsed
    /// a transient `Err` (EMFILE/ENFILE/EINTR under parallel fd pressure) or an
    /// `Ok(None)` downgrade into an un-actionable flake; this turns the next
    /// occurrence into a one-line errno diagnosis while still requiring the
    /// lock to be genuinely held.
    fn assert_serve_lock_held(result: Result<Option<ServeLock>>) -> ServeLock {
        match result {
            Ok(Some(lock)) => lock,
            Ok(None) => panic!(
                "acquire_serve_lock downgraded to an unguarded start (Ok(None)) although no other holder exists in this test"
            ),
            Err(err) => panic!("acquire_serve_lock failed: {err:?}"),
        }
    }

    /// Acquire the serve lock after a prior holder was released, tolerating the
    /// brief window in which a just-released `flock` can still report busy when
    /// the release and the re-acquire race in the *same* process under heavy
    /// parallel test load. This asserts the guarantee that actually matters — a
    /// released lock is not *permanently* held — rather than instant
    /// availability; a real server releases on process exit, so production never
    /// hits this same-process window (and `acquire_serve_lock` rightly never
    /// retries a genuine `WouldBlock`). Still requires the lock to be genuinely
    /// acquired within the window, and panics with the concrete cause otherwise.
    fn acquire_released_serve_lock(dir: &Path) -> ServeLock {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match acquire_serve_lock(dir, false) {
                Ok(Some(lock)) => return lock,
                other => {
                    if std::time::Instant::now() >= deadline {
                        return assert_serve_lock_held(other);
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }

    #[test]
    fn transient_errors_are_retriable_but_a_busy_lock_is_not() {
        use std::io::{Error, ErrorKind};
        // EINTR is transient and cross-platform via ErrorKind::Interrupted.
        assert!(is_transient_serve_lock_error(&Error::from(
            ErrorKind::Interrupted
        )));
        #[cfg(unix)]
        {
            // EMFILE / ENFILE fd exhaustion is transient.
            assert!(is_transient_serve_lock_error(&Error::from_raw_os_error(24)));
            assert!(is_transient_serve_lock_error(&Error::from_raw_os_error(23)));
        }
        // A contended lock (WouldBlock) is the "someone else owns it" signal:
        // it is busy, never transient, and must not be retried away.
        let busy = Error::from(ErrorKind::WouldBlock);
        assert!(!is_transient_serve_lock_error(&busy));
        assert!(crate::commands::hook_spool::is_drain_lock_busy_error(&busy));
    }

    #[test]
    fn second_server_on_the_same_data_dir_is_refused_and_names_the_holder() {
        let dir = TempDir::new().unwrap();
        let _first = assert_serve_lock_held(acquire_serve_lock(dir.path(), false));
        let err = acquire_serve_lock(dir.path(), false)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("--force"),
            "refusal must name the override: {err}"
        );
        assert!(
            err.contains(&format!("pid={}", std::process::id())),
            "refusal must name the holding process: {err}"
        );
    }

    #[test]
    fn force_starts_unguarded_while_the_holder_keeps_the_lock() {
        let dir = TempDir::new().unwrap();
        let _first = assert_serve_lock_held(acquire_serve_lock(dir.path(), false));
        assert!(acquire_serve_lock(dir.path(), true).unwrap().is_none());
        // --force bypasses the refusal, not the holder: a plain attempt still sees it.
        assert!(acquire_serve_lock(dir.path(), false).is_err());
    }

    #[test]
    fn a_released_serve_lock_does_not_lock_out_the_next_server() {
        let dir = TempDir::new().unwrap();
        {
            let _first = acquire_serve_lock(dir.path(), false).unwrap();
            // Dropping the holder is what process exit does to the flock: the
            // leftover .serve.lock file must not outlive the lock it named.
        }
        // Under heavy parallel `cargo test --workspace` load the just-released
        // flock can momentarily still report busy in this same process; retry
        // briefly so the assertion checks "not permanently locked out" rather
        // than instant availability.
        let _ = acquire_released_serve_lock(dir.path());
    }

    #[test]
    fn existing_users_require_nonempty_pepper_and_root_bearer() {
        for users_exist in [false, true] {
            for (pepper_label, token_pepper) in [
                ("missing", None),
                ("blank", Some("  ")),
                ("present", Some("pepper")),
            ] {
                for (bearer_label, bearer_token) in [
                    ("missing", None),
                    ("blank", Some("\t")),
                    ("present", Some("root-token")),
                ] {
                    let auth = AuthSettings {
                        token_pepper: token_pepper.map(str::to_string),
                        bearer_token: bearer_token.map(str::to_string),
                        ..AuthSettings::default()
                    };
                    let result =
                        validate_existing_users_auth(users_exist, users_exist, false, &auth);
                    let should_pass =
                        !users_exist || (pepper_label == "present" && bearer_label == "present");
                    assert_eq!(
                        result.is_ok(),
                        should_pass,
                        "users={users_exist}, pepper={pepper_label}, bearer={bearer_label}"
                    );
                }
            }
        }
    }

    #[test]
    fn native_api_key_pepper_preflight_is_independent_of_human_mode() {
        let missing = AuthSettings::default();
        assert!(validate_api_credential_pepper(true, &missing).is_err());

        let configured = AuthSettings {
            token_pepper: Some("pepper".into()),
            ..AuthSettings::default()
        };
        assert!(validate_api_credential_pepper(true, &configured).is_ok());
        assert!(validate_api_credential_pepper(false, &missing).is_ok());
    }

    #[tokio::test]
    async fn api_key_pepper_binding_refuses_a_mismatch_once_credentials_exist() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let original = AuthSettings {
            token_pepper: Some("original-pepper-with-enough-entropy".into()),
            ..AuthSettings::default()
        };
        let replacement = AuthSettings {
            token_pepper: Some("replacement-pepper-with-enough-entropy".into()),
            ..AuthSettings::default()
        };

        validate_api_credential_pepper_binding(&store, false, &original)
            .await
            .unwrap();
        assert!(
            store
                .reader
                .api_credential_pepper_verifier()
                .await
                .unwrap()
                .is_some()
        );
        validate_api_credential_pepper_binding(&store, true, &original)
            .await
            .unwrap();

        let mismatch = validate_api_credential_pepper_binding(&store, true, &replacement)
            .await
            .unwrap_err();
        assert!(
            mismatch.to_string().contains("does not match"),
            "unexpected error: {mismatch:#}"
        );

        validate_api_credential_pepper_binding(&store, false, &replacement)
            .await
            .unwrap();
        validate_api_credential_pepper_binding(&store, true, &replacement)
            .await
            .unwrap();
    }

    #[test]
    fn unauthenticated_non_loopback_http_requires_explicit_override() {
        let addresses = [
            ("127.0.0.1:49374", true),
            ("[::1]:49374", true),
            ("0.0.0.0:49374", false),
            ("[::]:49374", false),
            ("192.168.1.90:49374", false),
        ];

        for (address, loopback) in addresses {
            let local_addr: SocketAddr = address.parse().expect("valid test address");
            for auth_enabled in [false, true] {
                for allow_override in [false, true] {
                    // On a host, the bind address IS the evidence: an
                    // unauthenticated non-loopback bind is refused unless
                    // the operator overrode it.
                    let allowed = loopback || auth_enabled || allow_override;
                    assert_eq!(
                        validate_http_exposure(
                            local_addr,
                            auth_enabled,
                            false,
                            false,
                            allow_override,
                            false,
                            false,
                        )
                        .is_ok(),
                        allowed,
                        "address={address}, auth={auth_enabled}, override={allow_override}"
                    );
                }
            }
        }
    }

    #[test]
    fn human_auth_non_loopback_requires_secure_cookie_posture() {
        let remote: SocketAddr = "192.168.1.90:49374".parse().unwrap();
        assert!(validate_http_exposure(remote, true, true, false, false, false, false).is_err());
        assert!(validate_http_exposure(remote, true, true, false, true, false, true).is_err());
        assert_eq!(
            validate_http_exposure(remote, true, true, true, false, false, false).unwrap(),
            HttpExposure::Safe
        );
        assert_eq!(
            validate_http_exposure(remote, true, true, false, false, true, false).unwrap(),
            HttpExposure::InsecureHumanAuthByOverride
        );

        // The human-auth override must not become a second way to expose a
        // server with no authentication at all.
        assert!(validate_http_exposure(remote, false, false, false, false, true, false).is_err());
        assert!(validate_http_exposure(remote, false, true, false, false, true, false).is_err());

        let loopback: SocketAddr = "127.0.0.1:49374".parse().unwrap();
        assert_eq!(
            validate_http_exposure(loopback, true, true, false, false, true, false).unwrap(),
            HttpExposure::Safe
        );
    }

    /// The exposure notice must not be something a log level can switch off.
    /// `exposure_banner` is printed with `eprintln!`, outside the tracing
    /// `EnvFilter`, so `RUST_LOG=error` or `log_level = "error"` cannot hide
    /// that the server is reachable without a credential.
    #[test]
    fn every_unsafe_exposure_produces_an_operator_banner() {
        let addr: SocketAddr = "0.0.0.0:49374".parse().expect("valid test address");

        assert_eq!(exposure_banner(HttpExposure::Safe, addr), None);

        let override_banner = exposure_banner(HttpExposure::InsecureByOverride, addr)
            .expect("an unauthenticated override must be announced");
        assert!(override_banner.contains("NO AUTHENTICATION"));
        assert!(override_banner.contains("0.0.0.0:49374"));
        assert!(override_banner.contains("--allow-insecure-no-auth"));

        let human_banner = exposure_banner(HttpExposure::InsecureHumanAuthByOverride, addr)
            .expect("an insecure human-auth override must be announced");
        assert!(human_banner.contains("HUMAN AUTHENTICATION"));
        assert!(human_banner.contains("--allow-insecure-human-auth"));
        assert!(human_banner.contains("session cookies"));

        let container_banner = exposure_banner(HttpExposure::UndeterminedInContainer, addr)
            .expect("an unauthenticated container bind must be announced");
        assert!(container_banner.contains("NO AUTHENTICATION"));
        assert!(container_banner.contains("0.0.0.0:49374"));
        // The remedy has to be in the text: the operator reading this on a
        // terminal has no log collector to go digging in.
        assert!(container_banner.contains("AI_MEMORY_AUTH_TOKEN"));
    }

    /// The Quick Start shape from #407 is exactly the one #902 reports as
    /// silently exposed, so the two must agree: still not refused, but now
    /// unconditionally announced.
    #[test]
    fn the_quick_start_container_bind_is_announced_not_refused() {
        let quick_start: SocketAddr = "0.0.0.0:49374".parse().expect("valid test address");

        let exposure = validate_http_exposure(quick_start, false, false, false, false, false, true)
            .expect("must not refuse");
        assert_eq!(exposure, HttpExposure::UndeterminedInContainer);
        assert!(exposure_banner(exposure, quick_start).is_some());

        // With a token configured there is nothing to announce.
        let authed = validate_http_exposure(quick_start, true, false, false, false, false, true)
            .expect("auth is fine");
        assert_eq!(exposure_banner(authed, quick_start), None);
    }

    /// Regression for #407. The published image binds `0.0.0.0` because that
    /// is the only way `-p` publishing works, so the host-side rule above
    /// refused every container started from the documented Quick Start and
    /// left it crash-looping under `--restart unless-stopped`.
    #[test]
    fn containers_warn_instead_of_refusing_because_the_bind_proves_nothing() {
        let quick_start: SocketAddr = "0.0.0.0:49374".parse().expect("valid test address");

        // The exact Quick Start shape: no token, no override, in a container.
        assert_eq!(
            validate_http_exposure(quick_start, false, false, false, false, false, true)
                .expect("must not refuse"),
            HttpExposure::UndeterminedInContainer,
        );

        // Identical inputs on a host still refuse — the carve-out is scoped
        // to the container case and does not soften the host rule.
        assert!(
            validate_http_exposure(quick_start, false, false, false, false, false, false).is_err()
        );

        // A container is not a blanket downgrade: with machine auth configured
        // the verdict is Safe, so the operator gets no spurious warning.
        assert_eq!(
            validate_http_exposure(quick_start, true, false, false, false, false, true)
                .expect("auth is fine"),
            HttpExposure::Safe,
        );

        // An explicit override still reports as an override, not as the
        // container case, so the startup log keeps naming the real reason.
        assert_eq!(
            validate_http_exposure(quick_start, false, false, false, true, false, true)
                .expect("override is fine"),
            HttpExposure::InsecureByOverride,
        );

        // Loopback inside a container is plain Safe.
        let loopback: SocketAddr = "127.0.0.1:49374".parse().expect("valid test address");
        assert_eq!(
            validate_http_exposure(loopback, false, false, false, false, false, true)
                .expect("loopback is fine"),
            HttpExposure::Safe,
        );
    }

    #[test]
    fn trusted_proxy_configuration_requires_distinct_credentials() {
        let missing_root = AuthSettings {
            actor_proxy_bearer_token: Some("proxy-token".into()),
            ..AuthSettings::default()
        };
        assert!(validate_trusted_proxy_auth(&missing_root).is_err());

        let shared = AuthSettings {
            bearer_token: Some("same-token".into()),
            actor_proxy_bearer_token: Some(" same-token ".into()),
            ..AuthSettings::default()
        };
        assert!(validate_trusted_proxy_auth(&shared).is_err());

        let valid = AuthSettings {
            bearer_token: Some("root-token".into()),
            actor_proxy_bearer_token: Some("proxy-token".into()),
            ..AuthSettings::default()
        };
        assert!(validate_trusted_proxy_auth(&valid).is_ok());
        assert!(trusted_proxy_identity_enabled(&valid));
    }

    #[test]
    fn root_oidc_identity_requires_issuer_and_subject_together() {
        for (issuer, subject, valid) in [
            (None, None, true),
            (Some("https://idp.example"), None, false),
            (None, Some("root-subject"), false),
            (Some("https://idp.example"), Some("root-subject"), true),
        ] {
            let auth = AuthSettings {
                root_issuer: issuer.map(str::to_string),
                root_subject: subject.map(str::to_string),
                ..AuthSettings::default()
            };
            assert_eq!(
                validate_trusted_proxy_auth(&auth).is_ok(),
                valid,
                "issuer={issuer:?}, subject={subject:?}"
            );
        }
    }

    #[test]
    fn maintenance_start_delay_handles_never_overdue_and_remaining_cadence() {
        let interval = Duration::from_secs(120);
        let now = 1_000_000_000i64;
        assert_eq!(
            maintenance_start_delay(None, now, interval),
            MAINTENANCE_STARTUP_DELAY_CAP
        );
        assert_eq!(
            maintenance_start_delay(Some(now - 120_000_000), now, interval),
            MAINTENANCE_STARTUP_DELAY_CAP
        );
        assert_eq!(
            maintenance_start_delay(Some(now - 30_000_000), now, interval),
            Duration::from_secs(90)
        );
        assert_eq!(
            maintenance_start_delay(None, now, Duration::from_secs(10)),
            Duration::from_secs(10)
        );
        assert_eq!(
            maintenance_start_delay(Some(i64::MAX), now, interval),
            interval,
            "future/extreme persisted timestamps cannot defer beyond interval"
        );
        assert_eq!(
            maintenance_start_delay(Some(i64::MIN), i64::MAX, interval),
            MAINTENANCE_STARTUP_DELAY_CAP,
            "opposite-sign extremes must not overflow"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn persisted_maintenance_retries_failures_and_waits_after_success() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let attempts_for_tick = attempts.clone();
        let reader_for_state = store.reader.clone();
        let task = tokio::spawn(run_persisted_maintenance_job(
            store.writer.clone(),
            ai_memory_store::MaintenanceJob::ForgetSweep,
            Duration::from_secs(2),
            move || {
                let reader = reader_for_state.clone();
                async move {
                    Ok(reader
                        .maintenance_job_last_success(ai_memory_store::MaintenanceJob::ForgetSweep)
                        .await?)
                }
            },
            || jiff::Timestamp::now().as_microsecond(),
            move || {
                let attempts = attempts_for_tick.clone();
                let events = events.clone();
                async move {
                    let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                    events.send(attempt).unwrap();
                    if attempt == 1 {
                        anyhow::bail!("injected failure");
                    }
                    Ok(())
                }
            },
        ));

        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(received.recv().await, Some(1));
        assert_eq!(
            store
                .reader
                .maintenance_job_last_success(ai_memory_store::MaintenanceJob::ForgetSweep)
                .await
                .unwrap(),
            None,
            "failed ticks must not advance persisted cadence"
        );

        tokio::time::advance(Duration::from_millis(1999)).await;
        tokio::task::yield_now().await;
        assert!(received.try_recv().is_err(), "failure retry is not early");
        tokio::time::advance(Duration::from_millis(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(received.try_recv(), Ok(2));
        wait_for_maintenance_success(&store, ai_memory_store::MaintenanceJob::ForgetSweep).await;

        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(
            received.try_recv().is_err(),
            "next tick waits full interval"
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(received.recv().await, Some(3));
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn maintenance_state_read_failure_retries_before_running_work() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let work = Arc::new(AtomicUsize::new(0));
        let reads_for_loader = reads.clone();
        let work_for_tick = work.clone();
        let task = tokio::spawn(run_persisted_maintenance_job(
            store.writer.clone(),
            ai_memory_store::MaintenanceJob::RuleLint,
            Duration::from_secs(2),
            move || {
                let reads = reads_for_loader.clone();
                async move {
                    if reads.fetch_add(1, Ordering::SeqCst) == 0 {
                        anyhow::bail!("injected cadence read failure");
                    }
                    Ok(None)
                }
            },
            || jiff::Timestamp::now().as_microsecond(),
            move || {
                let work = work_for_tick.clone();
                async move {
                    work.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        ));

        tokio::task::yield_now().await;
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert_eq!(
            work.load(Ordering::SeqCst),
            0,
            "read failure must not run work"
        );
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        assert_eq!(
            work.load(Ordering::SeqCst),
            0,
            "successful retry still observes startup delay"
        );
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        assert_eq!(work.load(Ordering::SeqCst), 1);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn persisted_loop_runs_one_bounded_startup_catchup_for_never_and_overdue() {
        const NOW: i64 = 10_000_000;
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let never_events = events.clone();
        let overdue_events = events.clone();
        let never = tokio::spawn(run_persisted_maintenance_job(
            store.writer.clone(),
            ai_memory_store::MaintenanceJob::ForgetSweep,
            Duration::from_secs(2),
            || async { Ok(None) },
            || NOW,
            move || {
                let events = never_events.clone();
                async move {
                    events.send("never").unwrap();
                    Ok(())
                }
            },
        ));
        let overdue = tokio::spawn(run_persisted_maintenance_job(
            store.writer.clone(),
            ai_memory_store::MaintenanceJob::RuleLint,
            Duration::from_secs(2),
            || async { Ok(Some(NOW - 2_000_000)) },
            || NOW,
            move || {
                let events = overdue_events.clone();
                async move {
                    events.send("overdue").unwrap();
                    Ok(())
                }
            },
        ));
        tokio::task::yield_now().await;
        assert!(received.try_recv().is_err());
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        let mut seen = [false, false];
        while let Ok(event) = received.try_recv() {
            match event {
                "never" => seen[0] = true,
                "overdue" => seen[1] = true,
                _ => unreachable!(),
            }
        }
        assert_eq!(seen, [true, true]);
        tokio::task::yield_now().await;
        assert!(
            received.try_recv().is_err(),
            "no immediate repeat after catch-up"
        );
        never.abort();
        overdue.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn persisted_loop_waits_exact_remaining_interval_when_not_due() {
        const NOW: i64 = 20_000_000;
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(run_persisted_maintenance_job(
            store.writer.clone(),
            ai_memory_store::MaintenanceJob::ForgetSweep,
            Duration::from_secs(4),
            || async { Ok(Some(NOW - 1_000_000)) },
            || NOW,
            move || {
                let events = events.clone();
                async move {
                    events.send(()).unwrap();
                    Ok(())
                }
            },
        ));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(2999)).await;
        tokio::task::yield_now().await;
        assert!(received.try_recv().is_err());
        tokio::time::advance(Duration::from_millis(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(received.try_recv(), Ok(()));
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn persisted_loop_waits_after_long_tick_without_overlap() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(run_persisted_maintenance_job(
            store.writer.clone(),
            ai_memory_store::MaintenanceJob::RuleLint,
            Duration::from_secs(2),
            || async { Ok(None) },
            || 0,
            move || {
                let events = events.clone();
                async move {
                    events.send("start").unwrap();
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    events.send("end").unwrap();
                    Ok(())
                }
            },
        ));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        assert_eq!(received.try_recv(), Ok("start"));
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        assert!(
            received.try_recv().is_err(),
            "second tick cannot overlap long first tick"
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(received.try_recv(), Ok("end"));
        wait_for_maintenance_success(&store, ai_memory_store::MaintenanceJob::RuleLint).await;
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert!(
            received.try_recv().is_err(),
            "interval starts after completion"
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            received.try_recv(),
            Ok("start"),
            "next tick starts after the full post-completion interval"
        );
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn persisted_loop_restart_waits_remaining_interval_from_real_state() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let interval = Duration::from_secs(4);
        let (first_events, mut first_received) = tokio::sync::mpsc::unbounded_channel();
        let first = tokio::spawn(run_persisted_maintenance_job(
            store.writer.clone(),
            ai_memory_store::MaintenanceJob::ForgetSweep,
            interval,
            || async { Ok(None) },
            || 0,
            move || {
                let events = first_events.clone();
                async move {
                    events.send(()).unwrap();
                    Ok(())
                }
            },
        ));
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(interval).await;
        tokio::task::yield_now().await;
        assert_eq!(first_received.try_recv(), Ok(()));

        let persisted =
            wait_for_maintenance_success(&store, ai_memory_store::MaintenanceJob::ForgetSweep)
                .await;
        first.abort();

        // Restart one second into the persisted cadence: exactly three seconds remain.
        let (second_events, mut second_received) = tokio::sync::mpsc::unbounded_channel();
        let (state_loaded, mut state_loaded_received) = tokio::sync::mpsc::unbounded_channel();
        let second_reader = store.reader.clone();
        let second = tokio::spawn(run_persisted_maintenance_job(
            store.writer.clone(),
            ai_memory_store::MaintenanceJob::ForgetSweep,
            interval,
            move || {
                let reader = second_reader.clone();
                let state_loaded = state_loaded.clone();
                async move {
                    let state = reader
                        .maintenance_job_last_success(ai_memory_store::MaintenanceJob::ForgetSweep)
                        .await?;
                    state_loaded.send(()).unwrap();
                    Ok(state)
                }
            },
            move || persisted + 1_000_000,
            move || {
                let events = second_events.clone();
                async move {
                    events.send(()).unwrap();
                    Ok(())
                }
            },
        ));
        assert_eq!(state_loaded_received.recv().await, Some(()));
        tokio::time::advance(Duration::from_millis(2999)).await;
        tokio::task::yield_now().await;
        assert!(second_received.try_recv().is_err());
        tokio::time::advance(Duration::from_millis(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(second_received.try_recv(), Ok(()));
        second.abort();
    }

    #[tokio::test]
    async fn disabled_maintenance_creates_no_persisted_job_state() {
        let (_tmp, store, wiki, _ws, _first, _second) = two_project_wiki().await;
        let tasks = start_maintenance_scheduler(
            MaintenanceSettings {
                enabled: false,
                forget_sweep_interval_secs: 1,
                lint_interval_secs: 1,
                lint_llm_interval_secs: 0,
                embedding_backfill_interval_secs: 1,
                reconcile_tombstones_deleted_pages: false,
            },
            AutoImproveSettings::default(),
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            None,
            LlmProviders::default(),
            crate::config::DecaySettings::default(),
            crate::config::SessionsSettings::default(),
            crate::config::DreamSettings::default(),
            ai_memory_consolidate::ActivityClock::default(),
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
            false,
            false,
            None,
            true,
            CancellationToken::new(),
        )
        .await;
        assert!(tasks.is_empty());
        for job in [
            ai_memory_store::MaintenanceJob::ForgetSweep,
            ai_memory_store::MaintenanceJob::RuleLint,
        ] {
            assert_eq!(
                store
                    .reader
                    .maintenance_job_last_success(job)
                    .await
                    .unwrap(),
                None
            );
        }
    }

    /// An experience-only task provider starts the scheduler, but never past
    /// the documented `max_sessions_per_tick = 0` off switch or with the
    /// experience cadence off.
    #[tokio::test]
    async fn experience_only_provider_starts_scheduler_within_its_switches() {
        for (max_sessions_per_tick, experience_every_sessions, expected) in
            [(1, 1, 1), (0, 1, 0), (1, 0, 0)]
        {
            let (_tmp, store, wiki, _ws, _first, _second) = two_project_wiki().await;
            let mut auto_improve = AutoImproveSettings::default();
            auto_improve.scheduler.enabled = true;
            auto_improve.scheduler.interval_secs = 60;
            auto_improve.scheduler.max_sessions_per_tick = max_sessions_per_tick;
            auto_improve.scheduler.experience_every_sessions = experience_every_sessions;
            let mut providers = LlmProviders::default();
            providers
                .overrides
                .insert(LlmWorkload::Experience, Arc::new(PanicLlm));
            let tasks = start_maintenance_scheduler(
                MaintenanceSettings {
                    enabled: false,
                    ..MaintenanceSettings::default()
                },
                auto_improve,
                store.reader.clone(),
                store.writer.clone(),
                wiki,
                None,
                providers,
                crate::config::DecaySettings::default(),
                crate::config::SessionsSettings::default(),
                crate::config::DreamSettings::default(),
                ai_memory_consolidate::ActivityClock::default(),
                ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
                ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
                false,
                false,
                None,
                true,
                CancellationToken::new(),
            )
            .await;
            assert_eq!(
                tasks.len(),
                expected,
                "max_sessions_per_tick={max_sessions_per_tick} \
                 experience_every_sessions={experience_every_sessions}"
            );
            for task in tasks {
                task.abort();
            }
        }
    }

    #[tokio::test]
    async fn auto_improve_scheduler_startup_parks_interrupted_claims_only_with_serve_lock() {
        struct NoOpAutoImproveLlm;

        impl LlmProvider for NoOpAutoImproveLlm {
            fn name(&self) -> &'static str {
                "noop-auto-improve"
            }

            fn model(&self) -> &str {
                "noop-model"
            }

            fn complete<'life0, 'async_trait>(
                &'life0 self,
                _request: ChatRequest,
            ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    Ok(ChatResponse {
                        text: String::new(),
                        model: "noop-model".into(),
                        usage: None,
                    })
                })
            }

            fn complete_structured_raw<'life0, 'async_trait>(
                &'life0 self,
                _request: ChatRequest,
                _schema: serde_json::Value,
            ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    Ok(serde_json::json!({
                        "summary": "manual rerun succeeded",
                        "proposals": [],
                        "rejected_candidates": [],
                        "warnings": []
                    }))
                })
            }
        }

        let (_tmp, store, wiki, ws, proj, _second) = two_project_wiki().await;
        store
            .writer
            .ensure_auto_improve_scheduler_state(ws, proj)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;

        let sid = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                occurred_at: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    session_id: sid,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "interrupted review session".into(),
                    body: "verify startup recovery and manual rerun".into(),
                    importance: 5,
                    occurred_at: None,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
        store.writer.end_session(sid, None).await.unwrap();

        let candidates = store
            .reader
            .auto_improve_candidate_sessions(ws, proj, 0, 10)
            .await
            .unwrap();
        assert_eq!(candidates.len(), 1);
        assert!(
            store
                .writer
                .claim_auto_improve_scheduler_session(ws, proj, sid, candidates[0].ended_at)
                .await
                .unwrap()
        );

        let mut auto_improve = AutoImproveSettings::default();
        auto_improve.scheduler.enabled = true;
        auto_improve.scheduler.interval_secs = 3600;
        auto_improve.scheduler.max_sessions_per_tick = 1;
        let mut providers = LlmProviders::default();
        providers
            .overrides
            .insert(LlmWorkload::AutoImprove, Arc::new(PanicLlm));

        // Without the exclusive serve lock (`serve_lock.is_none()`), startup
        // must NOT park in-flight claims so an unguarded `--force` process
        // cannot disrupt an active sibling.
        let unguarded_tasks = start_maintenance_scheduler(
            MaintenanceSettings {
                enabled: false,
                ..MaintenanceSettings::default()
            },
            auto_improve.clone(),
            store.reader.clone(),
            store.writer.clone(),
            wiki.clone(),
            None,
            providers.clone(),
            crate::config::DecaySettings::default(),
            crate::config::SessionsSettings::default(),
            crate::config::DreamSettings::default(),
            ai_memory_consolidate::ActivityClock::default(),
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
            false,
            false,
            None,
            false,
            CancellationToken::new(),
        )
        .await;
        for task in unguarded_tasks {
            task.abort();
        }
        assert!(
            store
                .reader
                .auto_improve_parked_claims(ws, proj)
                .await
                .unwrap()
                .is_empty(),
            "startup without exclusive serve lock must not park in-flight claims"
        );

        // With the exclusive serve lock (`serve_lock.is_some()`), startup
        // parks the orphaned in-flight claim into `auto_improve_parked_claims`.
        let locked_tasks = start_maintenance_scheduler(
            MaintenanceSettings {
                enabled: false,
                ..MaintenanceSettings::default()
            },
            auto_improve,
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            None,
            providers,
            crate::config::DecaySettings::default(),
            crate::config::SessionsSettings::default(),
            crate::config::DreamSettings::default(),
            ai_memory_consolidate::ActivityClock::default(),
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
            false,
            false,
            None,
            true,
            CancellationToken::new(),
        )
        .await;
        for task in locked_tasks {
            task.abort();
        }

        let parked = store
            .reader
            .auto_improve_parked_claims(ws, proj)
            .await
            .unwrap();
        assert_eq!(parked.len(), 1);
        assert_eq!(parked[0].session_id, sid);
        assert_eq!(
            parked[0].attempts,
            ai_memory_store::AUTO_IMPROVE_CLAIM_MAX_ATTEMPTS
        );
        assert_eq!(
            parked[0].last_error.as_deref(),
            Some(ai_memory_store::INTERRUPTED_REVIEW_CLAIM_ERROR)
        );

        // Manual auto-improve still runs on the parked session.
        let review_cfg = ai_memory_consolidate::AutoImproveReviewConfig {
            min_observations: 0,
            min_session_duration_secs: 0,
            ..Default::default()
        };
        let report = ai_memory_consolidate::run_auto_improve_review(
            &store.reader,
            &NoOpAutoImproveLlm,
            ws,
            proj,
            sid,
            review_cfg,
        )
        .await
        .unwrap();
        assert_eq!(report.provider, "noop-auto-improve");
        assert_eq!(report.model, "noop-model");
        assert_eq!(report.session_id, sid.to_string());
    }

    #[tokio::test]
    async fn zero_interval_omits_only_that_maintenance_job() {
        for settings in [
            MaintenanceSettings {
                enabled: true,
                forget_sweep_interval_secs: 0,
                lint_interval_secs: 60,
                lint_llm_interval_secs: 0,
                embedding_backfill_interval_secs: 0,
                reconcile_tombstones_deleted_pages: false,
            },
            MaintenanceSettings {
                enabled: true,
                forget_sweep_interval_secs: 60,
                lint_interval_secs: 0,
                lint_llm_interval_secs: 0,
                embedding_backfill_interval_secs: 0,
                reconcile_tombstones_deleted_pages: false,
            },
        ] {
            let (_tmp, store, wiki, _ws, _first, _second) = two_project_wiki().await;
            let tasks = start_maintenance_scheduler(
                settings,
                AutoImproveSettings::default(),
                store.reader.clone(),
                store.writer.clone(),
                wiki,
                None,
                LlmProviders::default(),
                crate::config::DecaySettings::default(),
                crate::config::SessionsSettings::default(),
                crate::config::DreamSettings::default(),
                ai_memory_consolidate::ActivityClock::default(),
                ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
                ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
                false,
                false,
                None,
                true,
                CancellationToken::new(),
            )
            .await;
            // One enabled lint/sweep job plus the independent hollow-project job.
            assert_eq!(tasks.len(), 2);
            for task in tasks {
                task.abort();
            }
        }
    }

    /// The idle auto-end task starts only with maintenance enabled AND
    /// `idle_end_after_hours > 0`; either switch off leaves the task count
    /// unchanged.
    #[tokio::test]
    async fn idle_end_tick_does_not_start_when_disabled_or_maintenance_off() {
        let baseline = MaintenanceSettings {
            enabled: true,
            forget_sweep_interval_secs: 0,
            lint_interval_secs: 60,
            lint_llm_interval_secs: 0,
            embedding_backfill_interval_secs: 0,
            reconcile_tombstones_deleted_pages: false,
        };
        // Key at 0: the baseline task count (one lint job + hollow-project job).
        let (_tmp, store, wiki, _ws, _first, _second) = two_project_wiki().await;
        let tasks = start_maintenance_scheduler(
            baseline.clone(),
            AutoImproveSettings::default(),
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            None,
            LlmProviders::default(),
            crate::config::DecaySettings::default(),
            crate::config::SessionsSettings::default(),
            crate::config::DreamSettings::default(),
            ai_memory_consolidate::ActivityClock::default(),
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
            false,
            false,
            None,
            true,
            CancellationToken::new(),
        )
        .await;
        assert_eq!(tasks.len(), 2);
        for task in tasks {
            task.abort();
        }

        // Key on: exactly one extra task — the idle auto-end loop.
        let (_tmp, store, wiki, _ws, _first, _second) = two_project_wiki().await;
        let tasks = start_maintenance_scheduler(
            baseline.clone(),
            AutoImproveSettings::default(),
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            None,
            LlmProviders::default(),
            crate::config::DecaySettings::default(),
            crate::config::SessionsSettings {
                idle_end_after_hours: 1,
            },
            crate::config::DreamSettings::default(),
            ai_memory_consolidate::ActivityClock::default(),
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
            false,
            false,
            None,
            true,
            CancellationToken::new(),
        )
        .await;
        assert_eq!(tasks.len(), 3);
        for task in tasks {
            task.abort();
        }

        // Maintenance disabled with the key on: nothing starts.
        let (_tmp, store, wiki, _ws, _first, _second) = two_project_wiki().await;
        let tasks = start_maintenance_scheduler(
            MaintenanceSettings {
                enabled: false,
                ..baseline
            },
            AutoImproveSettings::default(),
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            None,
            LlmProviders::default(),
            crate::config::DecaySettings::default(),
            crate::config::SessionsSettings {
                idle_end_after_hours: 1,
            },
            crate::config::DreamSettings::default(),
            ai_memory_consolidate::ActivityClock::default(),
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
            true,
            true,
            None,
            true,
            CancellationToken::new(),
        )
        .await;
        assert!(tasks.is_empty());
    }

    /// With the key on, the first real pass (one fixed interval after start,
    /// fast-forwarded with paused `tokio::time`) ends an idle session with
    /// the page, the watermark, the audit row and the consolidation job —
    /// no real sleeping.
    #[tokio::test]
    async fn idle_end_tick_ends_an_idle_session_on_the_first_pass() {
        let (_tmp, store, wiki, ws, proj, _second) = two_project_wiki().await;
        tokio::time::pause();
        let now = jiff::Timestamp::now().as_microsecond();
        let last_activity = now - 2 * 3_600_000_000; // two hours ago.
        let sid = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::Codex,
                cwd: Some("/repo".into()),
                actor_user: None,
                occurred_at: Some(last_activity),
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    session_id: sid,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "idle scheduler test".into(),
                    body: "prompt two hours ago".into(),
                    importance: 5,
                    occurred_at: Some(last_activity),
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();

        let tasks = start_maintenance_scheduler(
            MaintenanceSettings {
                enabled: true,
                forget_sweep_interval_secs: 0,
                lint_interval_secs: 0,
                lint_llm_interval_secs: 0,
                embedding_backfill_interval_secs: 0,
                reconcile_tombstones_deleted_pages: false,
            },
            AutoImproveSettings::default(),
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            None,
            LlmProviders::default(),
            crate::config::DecaySettings::default(),
            crate::config::SessionsSettings {
                idle_end_after_hours: 1,
            },
            crate::config::DreamSettings::default(),
            ai_memory_consolidate::ActivityClock::default(),
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
            true,
            true,
            None,
            true,
            CancellationToken::new(),
        )
        .await;

        // The settle tick already fired; let the spawned task register its
        // first real interval timer, then fast-forward one fixed interval so
        // the first real pass runs.
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(std::time::Duration::from_secs(
            ai_memory_hooks::IDLE_END_INTERVAL_SECS,
        ))
        .await;
        // The writer runs on its own OS thread, which the paused clock does
        // not pace: under a loaded test run the end-session transaction can
        // still be in flight after any number of virtual advances, so each
        // poll also yields a little real time, bounded by a real deadline.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut ended = false;
        while std::time::Instant::now() < deadline {
            let disp = store
                .reader
                .session_end_disposition(sid, ws, proj, AgentKind::Codex)
                .await
                .unwrap();
            if matches!(disp, ai_memory_store::SessionEndDisposition::AlreadyEnded) {
                ended = true;
                break;
            }
            tokio::time::advance(std::time::Duration::from_millis(10)).await;
            tokio::task::spawn_blocking(|| {
                std::thread::sleep(std::time::Duration::from_millis(5));
            })
            .await
            .unwrap();
        }
        assert!(ended, "the first pass must end the idle session");

        // Page written, tick-clock ended_at (last activity in the audit
        // detail), audit row, consolidation job.
        let page = store
            .reader
            .latest_page_id_by_ids(ws, proj, format!("sessions/{sid}.md"))
            .await
            .unwrap();
        assert!(page.is_some());
        let audit = store
            .reader
            .list_audit_events(ai_memory_store::AuditLogFilter {
                op: Some("idle_session_end".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(audit.len(), 1);
        assert!(
            audit[0].at >= now && audit[0].at < now + 60_000_000_000,
            "ended_at is the tick's clock (the discovery is ordered by ended_at): {}",
            audit[0].at
        );
        assert!(
            audit[0].detail.contains(&last_activity.to_string()),
            "the last activity survives in the audit detail: {}",
            audit[0].detail
        );
        // Claim with a fresh clock: the enqueue's `requested_at` is the
        // tick's wall time, after this test's `now`.
        let now_after = jiff::Timestamp::now().as_microsecond();
        let job = store
            .writer
            .claim_session_consolidation(now_after + 1_000, now_after - 1_000)
            .await
            .unwrap();
        assert_eq!(job.map(|j| j.session_id()), Some(sid));
        for task in tasks {
            task.abort();
        }
    }

    struct PanicLlm;

    impl LlmProvider for PanicLlm {
        fn name(&self) -> &'static str {
            "panic"
        }

        fn model(&self) -> &str {
            "panic"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { panic!("preflight-skipped scheduler test must not call LLM") })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { panic!("preflight-skipped scheduler test must not call LLM") })
        }
    }

    struct SuccessfulConsolidationLlm;

    impl LlmProvider for SuccessfulConsolidationLlm {
        fn name(&self) -> &'static str {
            "successful-consolidation"
        }

        fn model(&self) -> &str {
            "test"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Ok(ChatResponse {
                    text: "unused".into(),
                    usage: None,
                    model: "test".into(),
                })
            })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Ok(serde_json::json!({
                    "title": "Compiled session",
                    "body_markdown": "Durable worker completed this session.",
                    "tags": ["test"]
                }))
            })
        }
    }

    /// A provider that answers HTTP 400 with a private body; the persisted
    /// `last_error` must stay a redacted class/status summary.
    struct Provider400ConsolidationLlm;

    impl LlmProvider for Provider400ConsolidationLlm {
        fn name(&self) -> &'static str {
            "provider-400-consolidation"
        }

        fn model(&self) -> &str {
            "test"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Err(ai_memory_llm::LlmError::Provider {
                    status: 400,
                    body: "SENTINEL_PRIVATE_BODY".into(),
                    retry_after: None,
                })
            })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Err(ai_memory_llm::LlmError::Provider {
                    status: 400,
                    body: "SENTINEL_PRIVATE_BODY".into(),
                    retry_after: None,
                })
            })
        }
    }

    /// Which fixed failure a [`FailingConsolidationLlm`] surfaces.
    #[derive(Clone, Copy)]
    enum ConsolidationFailure {
        /// The provider's structured JSON did not parse (deterministic).
        MalformedJson,
        /// The provider answered with a shape the structured decoder rejects.
        UnexpectedShape,
        /// The provider stopped at its output budget before completing JSON.
        TruncatedResponse,
        /// The provider returned HTTP 2xx with no usable content.
        EmptyContent,
        /// The configured credential is rejected or expired: the same key
        /// fails identically on every later attempt (deterministic).
        ExpiredAuth,
        /// The provider rejected the request itself with a 4xx other than
        /// `429`, which an unchanged prompt reproduces (deterministic).
        MalformedRequest,
        /// The provider is rate-limiting: a later attempt may clear it.
        RateLimited,
        /// The gateway has no backend for the request.
        NoBackend,
        BillingExhausted(Option<Duration>),
    }

    /// Structured-output failure fixture: counts calls (proving the prompt
    /// is never re-sent) and fails every structured completion with the
    /// fixed error.
    struct FailingConsolidationLlm {
        failure: ConsolidationFailure,
        calls: std::sync::Arc<AtomicUsize>,
    }

    impl LlmProvider for FailingConsolidationLlm {
        fn name(&self) -> &'static str {
            "failing-consolidation"
        }

        fn model(&self) -> &str {
            "test"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { panic!("session consolidation uses structured output") })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let calls = self.calls.clone();
            let failure = self.failure;
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                let error = match failure {
                    ConsolidationFailure::MalformedJson => {
                        LlmError::Serde("missing field `title`".into())
                    }
                    ConsolidationFailure::UnexpectedShape => {
                        LlmError::UnexpectedShape("no tool block".into())
                    }
                    ConsolidationFailure::TruncatedResponse => LlmError::TruncatedResponse {
                        model: "test-model".into(),
                        completion_tokens: Some(8000),
                    },
                    ConsolidationFailure::EmptyContent => LlmError::EmptyContent {
                        model: "test-model".into(),
                    },
                    ConsolidationFailure::ExpiredAuth => LlmError::Auth("api key expired".into()),
                    ConsolidationFailure::MalformedRequest => LlmError::Provider {
                        status: 400,
                        body: "bad request".into(),
                        retry_after: None,
                    },
                    ConsolidationFailure::RateLimited => LlmError::Provider {
                        status: 429,
                        body: "rate limited".into(),
                        retry_after: None,
                    },
                    ConsolidationFailure::NoBackend => LlmError::Provider {
                        status: 503,
                        body: r#"{"error":{"type":"llm_unavailable"}}"#.into(),
                        retry_after: Some(Duration::ZERO),
                    },
                    ConsolidationFailure::BillingExhausted(retry_after) => LlmError::Provider {
                        status: 429,
                        body: r#"{"error":{"code":"insufficient_quota"}}"#.into(),
                        retry_after,
                    },
                };
                Err(error)
            })
        }
    }

    // The classifier decides the queue's terminal set by variant, never by
    // message text, and for an LLM failure it decides it with
    // `LlmError::is_transient` — the predicate the in-process consolidation
    // and bootstrap retry loops already use. Every deterministic failure is
    // terminal at any queue attempt, and every failure a later attempt may
    // plausibly clear is not.
    #[tokio::test]
    async fn is_terminal_session_consolidation_error_classifies_by_variant() {
        use ai_memory_consolidate::ConsolidatorError;

        let terminal = [
            ConsolidatorError::Serde("truncated json".into()),
            // Map-reduce validation is deterministic: one queue attempt.
            ConsolidatorError::UngroundedExtractions("private id".into()),
            ConsolidatorError::IncompleteCoverage("private id".into()),
            ConsolidatorError::ChunkDoesNotFit,
            ConsolidatorError::Llm(LlmError::AllCandidatesFailed {
                attempted: 1,
                summary: "mixed provider failure".into(),
                outage: None,
            }),
            ConsolidatorError::Llm(LlmError::Serde("missing field `title`".into())),
            ConsolidatorError::Llm(LlmError::UnexpectedShape("no tool block".into())),
            ConsolidatorError::Llm(LlmError::TruncatedResponse {
                model: "test-model".into(),
                completion_tokens: Some(8000),
            }),
            ConsolidatorError::Llm(LlmError::EmptyContent {
                model: "test-model".into(),
            }),
            // Deterministic provider-side failures the queue must not re-send
            // either: the credential, the missing configuration, the derived
            // schema and a malformed-request 4xx all fail identically on the
            // next attempt.
            ConsolidatorError::Llm(LlmError::Auth("expired".into())),
            ConsolidatorError::Llm(LlmError::NotConfigured("no key".into())),
            ConsolidatorError::Llm(LlmError::Schema("bad".into())),
            ConsolidatorError::Llm(LlmError::Provider {
                status: 401,
                body: "invalid api key".into(),
                retry_after: None,
            }),
            ConsolidatorError::Llm(LlmError::Provider {
                status: 400,
                body: "bad request".into(),
                retry_after: None,
            }),
        ];
        for error in &terminal {
            assert!(
                is_terminal_session_consolidation_error(error),
                "a deterministic structured-response failure must be terminal: {error:?}"
            );
        }

        // A refused connection: a reserved loopback port that never listens.
        let refusing = ai_memory_test_support::refusing_port();
        let connect = reqwest::get(format!("{}/v1", refusing.url()))
            .await
            .expect_err("a closed loopback port must refuse the connection");
        assert!(
            connect.is_connect(),
            "the fixture must be a pre-send connection failure"
        );

        // Pre-send and provider-status failures a later attempt may plausibly
        // clear keep the queue's bounded backoff, whatever the message says.
        let not_terminal = [
            ConsolidatorError::Llm(LlmError::Provider {
                status: 429,
                body: "rate limited".into(),
                retry_after: None,
            }),
            ConsolidatorError::Llm(LlmError::Provider {
                status: 503,
                body: "capacity".into(),
                retry_after: None,
            }),
            ConsolidatorError::Llm(LlmError::Provider {
                status: 502,
                body: "bad gateway".into(),
                retry_after: None,
            }),
            ConsolidatorError::Llm(LlmError::Http(connect)),
            // Exhausted credit or quota: not retried in place, but kept on
            // the queue's backoff so a top-up or quota reset can clear it.
            ConsolidatorError::Llm(LlmError::Provider {
                status: 400,
                body: r#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."}}"#.into(),
                retry_after: None,
            }),
            ConsolidatorError::Llm(LlmError::Provider {
                status: 429,
                body: r#"{"error":{"type":"insufficient_quota","code":"insufficient_quota"}}"#.into(),
                retry_after: None,
            }),
        ];
        for error in &not_terminal {
            assert!(
                !is_terminal_session_consolidation_error(error),
                "a failure a later attempt may clear must keep the queue retrying: {error:?}"
            );
        }
    }

    #[test]
    fn fallback_transport_failure_is_retryable_and_redacted_for_outage_recovery() {
        let error =
            ai_memory_consolidate::ConsolidatorError::Llm(LlmError::FallbackTransportUnreachable {
                attempted: 2,
                summary: "first/model: http; second/model: http".into(),
                outage: None,
            });
        assert!(is_transport_unreachable_session_consolidation_error(&error));
        assert!(!is_terminal_session_consolidation_error(&error));
        assert_eq!(
            ai_memory_consolidate::redacted_error_summary(&error),
            "consolidation failed: class=fallback-transport-unreachable status=none"
        );
    }

    /// #678: the pointer is process memory, so `systemctl restart` mid-session
    /// drops it. An unscoped read then resolved through the baked default scope
    /// and reported zero counts for a project holding thousands of observations,
    /// through the success path. Seeding the shared slot from the last recorded
    /// activity makes that degraded answer a real one.
    #[tokio::test]
    async fn a_restart_seeds_the_active_project_fallback_from_the_last_activity() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace_id = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        // The baked default scope: empty, and where the bug parked every read.
        let scratch = store
            .writer
            .get_or_create_project(workspace_id, "scratch", None)
            .await
            .unwrap();
        let worked_in = store
            .writer
            .get_or_create_project(workspace_id, "real-project", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id,
                project_id: worked_in,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id,
                    project_id: worked_in,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "work".into(),
                    body: "the session that outlived the daemon".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::default(),
            ))
            .await
            .unwrap();

        // A pointer as empty as it is one instruction after a restart.
        let active_project = ActiveProject::new();
        seed_active_project_fallback(&store.reader, &active_project).await;
        assert_eq!(
            active_project.seeded(),
            Some((workspace_id, worked_in)),
            "the seed must name the project the last activity landed in"
        );
        assert_eq!(
            active_project.get(),
            None,
            "a reconstruction is not a publish: the shared slot stays empty"
        );

        // The live session's keyed entry died with the process, so its read
        // misses the map — and must now degrade to real data, not to `scratch`.
        let actor = ai_memory_core::ActorKey {
            user: None,
            session_id: Some(session_id.to_string()),
        };
        let resolved = ai_memory_store::ScopeResolver::new(&store.reader, workspace_id, scratch)
            .with_active_project(&active_project)
            .resolve_read_args(None, None, &actor)
            .await
            .unwrap();
        assert_eq!(
            resolved.as_tuple(),
            (workspace_id, worked_in),
            "an unscoped read after a restart must not silently answer for the baked default"
        );

        // ...while an unscoped WRITE from a caller the pointer cannot place is
        // untouched by the seed: it resolves exactly where it did before, so a
        // page is never attributed to a project reconstructed from a session
        // that is not this caller's.
        let written = ai_memory_store::ScopeResolver::new(&store.reader, workspace_id, scratch)
            .with_writer(&store.writer)
            .with_active_project(&active_project)
            .resolve_write_args(None, None, &actor)
            .await
            .unwrap();
        assert_eq!(
            written.scope.as_tuple(),
            (workspace_id, scratch),
            "the seed must not retarget unscoped writes"
        );
    }

    #[tokio::test]
    async fn seeding_never_overwrites_a_pointer_a_hook_already_published() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace_id = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let published = store
            .writer
            .get_or_create_project(workspace_id, "published", None)
            .await
            .unwrap();
        // Activity in a DIFFERENT project, or the seed no-ops and this test
        // passes with the guard deleted.
        let elsewhere = store
            .writer
            .get_or_create_project(workspace_id, "elsewhere", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id,
                project_id: elsewhere,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id,
                    project_id: elsewhere,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "work".into(),
                    body: "activity the seed would otherwise reach for".into(),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::default(),
            ))
            .await
            .unwrap();

        let active_project = ActiveProject::new();
        active_project.set(workspace_id, published);
        seed_active_project_fallback(&store.reader, &active_project).await;

        assert_eq!(
            active_project.get(),
            Some((workspace_id, published)),
            "a live pointer outranks anything the DB remembers"
        );
        assert_eq!(
            active_project.seeded(),
            None,
            "no seed is taken while a real publish already stands"
        );
    }

    /// Hang detector around the worker's test-only `completed` notify.
    /// The wait is that completion signal; the timeout only fails a stuck
    /// worker. Five seconds is enough on Linux CI. A loaded
    /// `windows-latest` runner has missed it (#2305).
    const WORKER_SETTLE_TIMEOUT: Duration = if cfg!(windows) {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(5)
    };

    async fn wait_for_worker_settled(completed: &tokio::sync::Notify, what: &'static str) {
        tokio::time::timeout(WORKER_SETTLE_TIMEOUT, completed.notified())
            .await
            .expect(what);
    }

    #[tokio::test]
    async fn session_consolidation_worker_consumes_and_completes_durable_job() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace_id = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project_id = store
            .writer
            .get_or_create_project(workspace_id, "project", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id,
                project_id,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id,
                    project_id,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "finish".into(),
                    body: "complete the durable job".into(),
                    importance: 8,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::default(),
            ))
            .await
            .unwrap();
        store.writer.end_session(session_id, None).await.unwrap();
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();

        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let consolidator = Arc::new(Consolidator::new(
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            Arc::new(SuccessfulConsolidationLlm),
            workspace_id,
            project_id,
        ));
        let notify = Arc::new(tokio::sync::Notify::new());
        let completed = Arc::new(tokio::sync::Notify::new());
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run_session_consolidation_worker(
            store.writer.clone(),
            store.reader.clone(),
            consolidator,
            test_consolidation_cooldown(&store),
            notify.clone(),
            cancel.child_token(),
            completed.clone(),
        ));
        notify.notify_one();

        wait_for_worker_settled(&completed, "worker should complete the queued job").await;

        let path = format!("sessions/{session_id}.md");
        assert!(
            store
                .reader
                .page_body_by_ids(workspace_id, project_id, &path)
                .await
                .unwrap()
                .is_some_and(|page| page.body.contains("Durable worker completed")),
            "queue completion must follow the durable wiki write"
        );

        cancel.cancel();
        task.await.unwrap();
        let now = jiff::Timestamp::now().as_microsecond();
        assert!(
            store
                .writer
                .claim_session_consolidation(now, now - 1)
                .await
                .unwrap()
                .is_none(),
            "completed work must not be claimed again"
        );
    }

    #[test]
    fn session_consolidation_retry_delay_uses_slow_outage_schedule_past_fast_attempts() {
        // Fast exponential schedule for standard transient errors.
        assert_eq!(
            session_consolidation_retry_delay(1, false),
            Duration::from_secs(30)
        );
        assert_eq!(
            session_consolidation_retry_delay(2, false),
            Duration::from_secs(60)
        );
        assert_eq!(
            session_consolidation_retry_delay(3, false),
            Duration::from_secs(120)
        );
        assert_eq!(
            session_consolidation_retry_delay(4, false),
            Duration::from_secs(240)
        );

        // Transport-unreachable errors share the fast schedule for attempts 1..4,
        // then switch to slow outage backoff: 30m -> 1h -> 2h -> 4h (capped).
        assert_eq!(
            session_consolidation_retry_delay(1, true),
            Duration::from_secs(30)
        );
        assert_eq!(
            session_consolidation_retry_delay(4, true),
            Duration::from_secs(240)
        );
        assert_eq!(
            session_consolidation_retry_delay(5, true),
            Duration::from_secs(30 * 60)
        );
        assert_eq!(
            session_consolidation_retry_delay(6, true),
            Duration::from_secs(60 * 60)
        );
        assert_eq!(
            session_consolidation_retry_delay(7, true),
            Duration::from_secs(2 * 60 * 60)
        );
        for attempt in 8..=11 {
            assert_eq!(
                session_consolidation_retry_delay(attempt, true),
                Duration::from_secs(4 * 60 * 60)
            );
        }
    }

    #[tokio::test]
    async fn session_consolidation_worker_passively_requeues_transport_failed_job_on_success() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace_id = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project_id = store
            .writer
            .get_or_create_project(workspace_id, "project", None)
            .await
            .unwrap();

        let create_ended_session = |sid: SessionId| {
            let writer = store.writer.clone();
            async move {
                writer
                    .begin_session(NewSession {
                        occurred_at: None,
                        id: sid,
                        workspace_id,
                        project_id,
                        agent_kind: AgentKind::Codex,
                        cwd: None,
                        actor_user: None,
                        origin: None,
                        lineage: None,
                    })
                    .await
                    .unwrap();
                writer
                    .insert_observation(Sanitized::new(
                        NewObservation {
                            occurred_at: None,
                            session_id: sid,
                            workspace_id,
                            project_id,
                            kind: ObservationKind::UserPrompt,
                            extension: None,
                            source_event: None,
                            title: "finish".into(),
                            body: "complete the durable job".into(),
                            importance: 8,
                            file_path: None,
                            trust_class: None,
                        },
                        &Sanitizer::default(),
                    ))
                    .await
                    .unwrap();
                writer.end_session(sid, None).await.unwrap();
                writer
                    .enqueue_session_consolidation(workspace_id, project_id, sid)
                    .await
                    .unwrap();
            }
        };

        let failed_transport_session = SessionId::new();
        let failed_terminal_session = SessionId::new();
        let healthy_session = SessionId::new();
        create_ended_session(failed_transport_session).await;
        create_ended_session(failed_terminal_session).await;
        create_ended_session(healthy_session).await;

        let now = jiff::Timestamp::now().as_microsecond();
        {
            let db = rusqlite::Connection::open(store.db_path()).unwrap();
            db.execute(
                "UPDATE session_consolidation_jobs \
                 SET state = 'failed', attempts = ?1, completed_at = ?2, \
                     last_error = ?3 \
                 WHERE session_id = ?4",
                rusqlite::params![
                    i64::from(ai_memory_store::SESSION_CONSOLIDATION_MAX_ATTEMPTS),
                    now - 10_000,
                    ai_memory_store::TRANSPORT_UNREACHABLE_CONSOLIDATION_ERROR,
                    failed_transport_session.as_bytes(),
                ],
            )
            .unwrap();
            db.execute(
                "UPDATE session_consolidation_jobs \
                 SET state = 'failed', attempts = 1, completed_at = ?1, \
                     last_error = 'consolidation failed: class=provider status=400' \
                 WHERE session_id = ?2",
                rusqlite::params![now - 10_000, failed_terminal_session.as_bytes()],
            )
            .unwrap();
        }

        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let consolidator = Arc::new(Consolidator::new(
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            Arc::new(SuccessfulConsolidationLlm),
            workspace_id,
            project_id,
        ));
        let notify = Arc::new(tokio::sync::Notify::new());
        let completed = Arc::new(tokio::sync::Notify::new());
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run_session_consolidation_worker(
            store.writer.clone(),
            store.reader.clone(),
            consolidator,
            test_consolidation_cooldown(&store),
            notify.clone(),
            cancel.child_token(),
            completed.clone(),
        ));
        notify.notify_one();

        // Expect two completions: first `healthy_session`, which passively
        // requeues `failed_transport_session`, then `failed_transport_session`.
        wait_for_worker_settled(&completed, "worker should complete healthy session").await;
        wait_for_worker_settled(
            &completed,
            "worker should passively recover and complete transport-failed session",
        )
        .await;

        cancel.cancel();
        task.await.unwrap();

        for sid in [healthy_session, failed_transport_session] {
            let path = format!("sessions/{sid}.md");
            assert!(
                store
                    .reader
                    .page_body_by_ids(workspace_id, project_id, &path)
                    .await
                    .unwrap()
                    .is_some_and(|page| page.body.contains("Durable worker completed")),
                "session {sid} must be consolidated after provider recovery"
            );
        }

        let db = rusqlite::Connection::open(store.db_path()).unwrap();
        let terminal_state: String = db
            .query_row(
                "SELECT state FROM session_consolidation_jobs WHERE session_id = ?1",
                rusqlite::params![failed_terminal_session.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            terminal_state, "failed",
            "non-transport terminal failed jobs must remain untouched on recovery"
        );
    }

    /// A PreCompact checkpoint job is an open session. The same worker must
    /// consume it without `end_session` and without the SessionEnd opt-in.
    #[tokio::test]
    async fn session_consolidation_worker_consumes_an_open_session_checkpoint() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace_id = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project_id = store
            .writer
            .get_or_create_project(workspace_id, "project", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id,
                project_id,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id,
                    project_id,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "checkpoint".into(),
                    body: "open session still running".into(),
                    importance: 8,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::default(),
            ))
            .await
            .unwrap();
        store
            .writer
            .enqueue_session_checkpoint(workspace_id, project_id, session_id)
            .await
            .unwrap();

        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let consolidator = Arc::new(Consolidator::new(
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            Arc::new(SuccessfulConsolidationLlm),
            workspace_id,
            project_id,
        ));
        let notify = Arc::new(tokio::sync::Notify::new());
        let completed = Arc::new(tokio::sync::Notify::new());
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run_session_consolidation_worker(
            store.writer.clone(),
            store.reader.clone(),
            consolidator,
            test_consolidation_cooldown(&store),
            notify.clone(),
            cancel.child_token(),
            completed.clone(),
        ));
        notify.notify_one();

        wait_for_worker_settled(
            &completed,
            "worker should complete the open-session checkpoint",
        )
        .await;

        let path = format!("sessions/{session_id}.md");
        assert!(
            store
                .reader
                .page_body_by_ids(workspace_id, project_id, &path)
                .await
                .unwrap()
                .is_some_and(|page| page.body.contains("Durable worker completed")),
            "checkpoint completion must follow the durable wiki write"
        );

        cancel.cancel();
        task.await.unwrap();
        let now = jiff::Timestamp::now().as_microsecond();
        assert!(
            store
                .writer
                .claim_session_consolidation(now, now - 1)
                .await
                .unwrap()
                .is_none(),
            "completed checkpoint must not be claimed again"
        );
    }

    /// The worker attributes the rewrite to the session owner, not anonymous.
    #[tokio::test]
    async fn session_consolidation_worker_attributes_checkpoint_to_session_owner() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace_id = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project_id = store
            .writer
            .get_or_create_project(workspace_id, "project", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id,
                project_id,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: Some("user:alice".into()),
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id,
                    project_id,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "checkpoint".into(),
                    body: "owned session still running".into(),
                    importance: 8,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::default(),
            ))
            .await
            .unwrap();
        store
            .writer
            .enqueue_session_checkpoint(workspace_id, project_id, session_id)
            .await
            .unwrap();

        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let consolidator = Arc::new(Consolidator::new(
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            Arc::new(SuccessfulConsolidationLlm),
            workspace_id,
            project_id,
        ));
        let notify = Arc::new(tokio::sync::Notify::new());
        let completed = Arc::new(tokio::sync::Notify::new());
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run_session_consolidation_worker(
            store.writer.clone(),
            store.reader.clone(),
            consolidator,
            test_consolidation_cooldown(&store),
            notify.clone(),
            cancel.child_token(),
            completed.clone(),
        ));
        notify.notify_one();

        wait_for_worker_settled(&completed, "worker should complete the owned checkpoint").await;
        cancel.cancel();
        task.await.unwrap();

        let path = format!("sessions/{session_id}.md");
        let page = store
            .reader
            .page_body_by_ids(workspace_id, project_id, &path)
            .await
            .unwrap()
            .expect("checkpoint page must exist");
        let frontmatter: serde_json::Value = serde_json::from_str(&page.frontmatter_json).unwrap();
        assert_eq!(
            frontmatter["last_modified_by"]["username"].as_str(),
            Some("alice"),
            "checkpoint rewrite must be attributed to the session owner: {frontmatter}"
        );
    }

    // Mutation captured: persisting the error's `Display` writes the private
    // provider body into the queue row; the worker must persist only the
    // redacted class/status summary, and a deterministic `400` settles the
    // job terminal instead of re-sending the same prompt.
    #[tokio::test]
    async fn session_end_worker_persists_redacted_summary_not_provider_body() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace_id = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project_id = store
            .writer
            .get_or_create_project(workspace_id, "project", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id,
                project_id,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id,
                    project_id,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "finish".into(),
                    body: "end the session".into(),
                    importance: 8,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::default(),
            ))
            .await
            .unwrap();
        store.writer.end_session(session_id, None).await.unwrap();
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();

        let consolidator = Arc::new(Consolidator::new(
            store.reader.clone(),
            store.writer.clone(),
            Wiki::new(tmp.path(), store.writer.clone()).unwrap(),
            Arc::new(Provider400ConsolidationLlm),
            workspace_id,
            project_id,
        ));
        let notify = Arc::new(tokio::sync::Notify::new());
        let completed = Arc::new(tokio::sync::Notify::new());
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run_session_consolidation_worker(
            store.writer.clone(),
            store.reader.clone(),
            consolidator,
            test_consolidation_cooldown(&store),
            notify.clone(),
            cancel.child_token(),
            completed.clone(),
        ));
        notify.notify_one();

        // Read the queue row through a read-only connection (WAL readers do
        // not block the writer): the row exists from enqueue, is `running`
        // while claimed, and settles with a `last_error` once the failure
        // lands.
        let db = rusqlite::Connection::open(store.db_path()).unwrap();
        let deadline = std::time::Instant::now() + WORKER_SETTLE_TIMEOUT;
        let (state, last_error, completed_at) = loop {
            let row = db
                .query_row(
                    "SELECT state, last_error, completed_at \
                     FROM session_consolidation_jobs WHERE session_id = ?1",
                    rusqlite::params![session_id.as_bytes()],
                    |r| {
                        Ok::<(String, Option<String>, Option<i64>), _>((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                        ))
                    },
                )
                .ok();
            if let Some(row) = &row
                && &row.0 != "running"
                && row.1.is_some()
            {
                break row.clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "failure row never settled"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        cancel.cancel();
        task.await.unwrap();

        assert_eq!(
            last_error.as_deref(),
            Some("consolidation failed: class=provider status=400"),
            "only the redacted class/status summary may be persisted"
        );
        let last_error = last_error.expect("checked above");
        assert!(
            !last_error.contains("SENTINEL_PRIVATE_BODY"),
            "provider body leaked into the queue row: {last_error}"
        );
        // A malformed-request `400` is deterministic (`LlmError::is_transient`
        // is false for every 4xx but `429`), so the job settles terminal on
        // the first attempt rather than re-sending the same prompt. The
        // terminal update stamps `completed_at` and leaves `state` out of
        // `pending`, which is what the claim query filters on.
        assert_eq!(
            state, "failed",
            "a deterministic 4xx must settle the job terminal"
        );
        assert!(
            completed_at.is_some(),
            "a terminal job must be stamped completed"
        );
    }

    /// An ended session with one observation and a queued SessionEnd job,
    /// plus a session page carrying `frontmatter`, as `memory_write_page`
    /// leaves it when the agent writes the page itself.
    async fn session_with_written_page(
        frontmatter: serde_json::Value,
    ) -> (TempDir, Store, Wiki, WorkspaceId, ProjectId, SessionId) {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace_id = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project_id = store
            .writer
            .get_or_create_project(workspace_id, "project", None)
            .await
            .unwrap();
        let session_id = enqueue_test_session(&store, workspace_id, project_id).await;
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        wiki.write_page(WritePageRequest {
            workspace_id,
            project_id,
            path: PagePath::new(format!("sessions/{session_id}.md")).unwrap(),
            frontmatter,
            body: "# Agent page\n\nWritten by the agent before the session ended.".into(),
            tier: Tier::Episodic,
            pinned: false,
            title: None,
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
        (tmp, store, wiki, workspace_id, project_id, session_id)
    }

    fn test_consolidation_cooldown(store: &Store) -> ConsolidationCooldown {
        ConsolidationCooldown::open(
            store.db_path().parent().unwrap(),
            [0; 32],
            ai_memory_llm::DEFAULT_QUOTA_COOLDOWN,
            &crate::config::ConsolidationSettings::default(),
        )
    }

    async fn enqueue_test_session(
        store: &Store,
        workspace_id: WorkspaceId,
        project_id: ProjectId,
    ) -> SessionId {
        enqueue_test_prompt(store, workspace_id, project_id, "complete the durable job").await
    }

    async fn enqueue_test_prompt(
        store: &Store,
        workspace_id: WorkspaceId,
        project_id: ProjectId,
        prompt: &str,
    ) -> SessionId {
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id,
                project_id,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id,
                    project_id,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "finish".into(),
                    body: prompt.into(),
                    importance: 8,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::default(),
            ))
            .await
            .unwrap();
        store.writer.end_session(session_id, None).await.unwrap();
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();
        session_id
    }

    #[tokio::test]
    async fn session_consolidation_billing_exhaustion_pauses_other_sessions() {
        exercise_session_consolidation_billing_pause(false).await;
    }

    #[tokio::test]
    async fn session_consolidation_billing_exhaustion_pauses_an_exhausted_chain() {
        exercise_session_consolidation_billing_pause(true).await;
    }

    async fn exercise_session_consolidation_billing_pause(routed: bool) {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(workspace, "test", None)
            .await
            .unwrap();
        let first = enqueue_test_session(&store, workspace, project).await;
        let second = enqueue_test_session(&store, workspace, project).await;
        let first_page = format!("sessions/{first}.md");
        write_test_page(
            &Wiki::new(tmp.path(), store.writer.clone()).unwrap(),
            workspace,
            project,
            &first_page,
            "heuristic",
            Tier::Episodic,
        )
        .await;
        let calls = Arc::new(AtomicUsize::new(0));
        let longer_hint = Some(Duration::from_secs(1200));
        let rejected_provider = |retry_after| {
            Arc::new(FailingConsolidationLlm {
                failure: ConsolidationFailure::BillingExhausted(retry_after),
                calls: calls.clone(),
            })
        };
        let exhausted_route = || -> Arc<dyn LlmProvider> {
            if routed {
                Arc::new(ai_memory_llm::FallbackLlmProvider::new(vec![
                    ai_memory_llm::Candidate::new(
                        "primary",
                        "test",
                        rejected_provider(longer_hint),
                    ),
                    ai_memory_llm::Candidate::new("fallback", "test", rejected_provider(None)),
                ]))
            } else {
                rejected_provider(longer_hint)
            }
        };
        let notify = Arc::new(tokio::sync::Notify::new());
        let completed = Arc::new(tokio::sync::Notify::new());
        let start_worker = |store: &Store, llm, cooldown| {
            let consolidator = Arc::new(Consolidator::new(
                store.reader.clone(),
                store.writer.clone(),
                Wiki::new(tmp.path(), store.writer.clone()).unwrap(),
                llm,
                workspace,
                project,
            ));
            let cancel = CancellationToken::new();
            let task = tokio::spawn(run_session_consolidation_worker(
                store.writer.clone(),
                store.reader.clone(),
                consolidator,
                cooldown,
                notify.clone(),
                cancel.child_token(),
                completed.clone(),
            ));
            (cancel, task)
        };
        let row = |store: &Store, id: SessionId| -> (String, usize) {
            rusqlite::Connection::open(store.db_path())
                .unwrap()
                .query_row(
                    "SELECT state, attempts FROM session_consolidation_jobs WHERE session_id = ?1",
                    rusqlite::params![id.as_bytes()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap()
        };
        let db_path = store.db_path().to_owned();
        let wait_for_retry = |expected_attempts| {
            let db_path = db_path.clone();
            async move {
                let db = rusqlite::Connection::open(db_path).unwrap();
                tokio::time::timeout(WORKER_SETTLE_TIMEOUT, async {
                    loop {
                        let pending: bool = db
                            .query_row(
                                "SELECT EXISTS(SELECT 1 FROM session_consolidation_jobs \
                                 WHERE session_id = ?1 AND state = 'pending' AND attempts = ?2)",
                                rusqlite::params![first.as_bytes(), expected_attempts],
                                |row| row.get(0),
                            )
                            .unwrap();
                        if pending {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("the first job should settle for retry");
            }
        };
        let requests_per_attempt = if routed { 2 } else { 1 };
        let before_failure = jiff::Timestamp::now().as_microsecond();
        let (cancel, worker) = start_worker(
            &store,
            exhausted_route(),
            test_consolidation_cooldown(&store),
        );
        wait_for_retry(1).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        cancel.cancel();
        worker.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), requests_per_attempt);
        assert_eq!(row(&store, second), ("pending".to_owned(), 0));
        assert!(
            store
                .reader
                .page_body_by_ids(workspace, project, &first_page)
                .await
                .unwrap()
                .is_some_and(|page| page.body.contains("heuristic"))
        );
        assert!(
            test_consolidation_cooldown(&store)
                .remaining(jiff::Timestamp::now().as_microsecond())
                .unwrap()
                > ai_memory_llm::DEFAULT_QUOTA_COOLDOWN,
            "the longer retry hint should survive reopen"
        );
        store.close().await;
        drop(store);

        let store = Store::open(tmp.path()).unwrap();
        let reopened_cooldown = test_consolidation_cooldown(&store);
        assert!(
            reopened_cooldown
                .remaining(before_failure + 900_000_000)
                .is_some(),
            "reopening must preserve the longer hint even at the earlier candidate's deadline"
        );
        assert!(
            reopened_cooldown
                .remaining(jiff::Timestamp::now().as_microsecond() + 1_200_000_000)
                .is_none(),
            "the longest applicable hint still gives the persisted pause a finite deadline"
        );
        let (cancel, worker) = start_worker(&store, exhausted_route(), reopened_cooldown);
        let (third, fourth) = tokio::join!(
            enqueue_test_session(&store, workspace, project),
            enqueue_test_session(&store, workspace, project),
        );
        notify.notify_one();
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
        worker.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), requests_per_attempt);
        for session in [second, third, fourth] {
            assert_eq!(row(&store, session), ("pending".to_owned(), 0));
        }

        // Simulate the persisted deadline passing while the worker is stopped.
        let expire = || {
            test_consolidation_cooldown(&store).clear(jiff::Timestamp::now().as_microsecond());
        };
        expire();
        let (cancel, worker) = start_worker(
            &store,
            exhausted_route(),
            test_consolidation_cooldown(&store),
        );
        wait_for_retry(2).await;
        cancel.cancel();
        worker.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), requests_per_attempt * 2);
        assert_eq!(row(&store, second), ("pending".to_owned(), 0));

        let cooldown = if routed {
            // Changing the configured route can also resume pending work.
            ConsolidationCooldown::open(
                tmp.path(),
                [1; 32],
                ai_memory_llm::DEFAULT_QUOTA_COOLDOWN,
                &crate::config::ConsolidationSettings::default(),
            )
        } else {
            expire();
            test_consolidation_cooldown(&store)
        };
        let recovered_route: Arc<dyn LlmProvider> = if routed {
            Arc::new(ai_memory_llm::FallbackLlmProvider::new(vec![
                ai_memory_llm::Candidate::new("primary", "test", rejected_provider(longer_hint)),
                ai_memory_llm::Candidate::new(
                    "fallback",
                    "recovered",
                    Arc::new(SuccessfulConsolidationLlm),
                ),
            ]))
        } else {
            Arc::new(SuccessfulConsolidationLlm)
        };
        let (cancel, worker) = start_worker(&store, recovered_route, cooldown);
        // The worker completes these jobs serially. Bound each wait for
        // progress and read the durable count because Notify can coalesce signals.
        while store
            .reader
            .session_consolidation_queue()
            .await
            .unwrap()
            .completed
            < 4
        {
            wait_for_worker_settled(&completed, "real queued work should drain after recovery")
                .await;
        }
        cancel.cancel();
        worker.await.unwrap();
        for (session, attempts) in [(first, 3), (second, 1), (third, 1), (fourth, 1)] {
            assert_eq!(row(&store, session), ("completed".to_owned(), attempts));
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            requests_per_attempt * 2 + usize::from(routed),
            "a healthy fallback should drain queued work after one primary billing failure"
        );
    }

    #[tokio::test]
    async fn session_consolidation_preserves_last_attempt_when_quota_circuits_are_already_open() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project = store
            .writer
            .get_or_create_project(workspace, "test", None)
            .await
            .unwrap();
        let session = enqueue_test_session(&store, workspace, project).await;
        let attempts = ai_memory_store::SESSION_CONSOLIDATION_MAX_ATTEMPTS - 1;
        for _ in 0..attempts {
            let now = jiff::Timestamp::now().as_microsecond();
            let job = store
                .writer
                .claim_session_consolidation(now, now - 1)
                .await
                .unwrap()
                .unwrap();
            store
                .writer
                .fail_session_consolidation(job, "fixture".into(), Some(now))
                .await
                .unwrap();
        }

        let calls = Arc::new(AtomicUsize::new(0));
        let rejected = Arc::new(FailingConsolidationLlm {
            failure: ConsolidationFailure::BillingExhausted(None),
            calls: calls.clone(),
        });
        let chain = Arc::new(ai_memory_llm::FallbackLlmProvider::new(vec![
            ai_memory_llm::Candidate::new("primary", "test", rejected.clone()),
            ai_memory_llm::Candidate::new("fallback", "test", rejected),
        ]));
        // Another foreground consumer used the shared chain before the worker.
        assert!(
            chain
                .complete_structured_raw(ChatRequest::user_prompt("fixture"), serde_json::json!({}))
                .await
                .unwrap_err()
                .is_quota_exhausted()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let consolidator = Arc::new(Consolidator::new(
            store.reader.clone(),
            store.writer.clone(),
            wiki.clone(),
            chain,
            workspace,
            project,
        ));
        let cancel = CancellationToken::new();
        let worker = tokio::spawn(run_session_consolidation_worker(
            store.writer.clone(),
            store.reader.clone(),
            consolidator,
            test_consolidation_cooldown(&store),
            Arc::new(tokio::sync::Notify::new()),
            cancel.child_token(),
            Arc::new(tokio::sync::Notify::new()),
        ));
        let db = rusqlite::Connection::open(store.db_path()).unwrap();
        let row = || -> (String, u32) {
            db.query_row(
                "SELECT state, attempts FROM session_consolidation_jobs WHERE session_id = ?1",
                rusqlite::params![session.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
        };
        tokio::time::timeout(WORKER_SETTLE_TIMEOUT, async {
            loop {
                let now = jiff::Timestamp::now().as_microsecond();
                if test_consolidation_cooldown(&store).remaining(now).is_some()
                    && row().0 != "running"
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker should persist the pause and release the claim");
        cancel.cancel();
        worker.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(row(), ("pending".to_owned(), attempts));

        test_consolidation_cooldown(&store).clear(jiff::Timestamp::now().as_microsecond());
        let page = run_worker_once(
            &store,
            wiki,
            Arc::new(SuccessfulConsolidationLlm),
            workspace,
            project,
            session,
        )
        .await;
        assert!(page.contains("Durable worker completed"));
        assert_eq!(row(), ("completed".to_owned(), attempts + 1));
    }

    /// Run the worker once over the queued job and return the session page body.
    async fn run_worker_once(
        store: &Store,
        wiki: Wiki,
        llm: Arc<dyn LlmProvider>,
        workspace_id: WorkspaceId,
        project_id: ProjectId,
        session_id: SessionId,
    ) -> String {
        let consolidator = Arc::new(Consolidator::new(
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            llm,
            workspace_id,
            project_id,
        ));
        let notify = Arc::new(tokio::sync::Notify::new());
        let completed = Arc::new(tokio::sync::Notify::new());
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run_session_consolidation_worker(
            store.writer.clone(),
            store.reader.clone(),
            consolidator,
            test_consolidation_cooldown(store),
            notify.clone(),
            cancel.child_token(),
            completed.clone(),
        ));
        notify.notify_one();
        wait_for_worker_settled(&completed, "worker should settle the queued job").await;
        cancel.cancel();
        task.await.unwrap();
        let now = jiff::Timestamp::now().as_microsecond();
        assert!(
            store
                .writer
                .claim_session_consolidation(now, now - 1)
                .await
                .unwrap()
                .is_none(),
            "a settled job must not be claimed again"
        );
        store
            .reader
            .page_body_by_ids(
                workspace_id,
                project_id,
                &format!("sessions/{session_id}.md"),
            )
            .await
            .unwrap()
            .map(|page| page.body)
            .unwrap_or_default()
    }

    /// The agent wrote the session page while the session was open: the
    /// worker completes the job without a completion (the provider panics if
    /// called) and keeps the page. The page's frontmatter predates the job's
    /// last observation, as every real in-session write does, and a stale
    /// `observation_generation` left by an older build changes nothing.
    #[tokio::test]
    async fn session_consolidation_worker_keeps_an_agent_page() {
        for frontmatter in [
            serde_json::json!({"consolidated_by": "agent"}),
            serde_json::json!({"consolidated_by": "agent", "observation_generation": 0}),
        ] {
            let (_tmp, store, wiki, workspace_id, project_id, session_id) =
                session_with_written_page(frontmatter.clone()).await;
            let body = run_worker_once(
                &store,
                wiki,
                Arc::new(PanicLlm),
                workspace_id,
                project_id,
                session_id,
            )
            .await;
            assert!(
                body.contains("Written by the agent"),
                "{frontmatter}: {body}"
            );
        }
    }

    /// Control: a session page no agent wrote is consolidated as before.
    #[tokio::test]
    async fn session_consolidation_worker_replaces_a_non_agent_page() {
        let (_tmp, store, wiki, workspace_id, project_id, session_id) =
            session_with_written_page(serde_json::json!({"consolidated": true})).await;
        let body = run_worker_once(
            &store,
            wiki,
            Arc::new(SuccessfulConsolidationLlm),
            workspace_id,
            project_id,
            session_id,
        )
        .await;
        assert!(body.contains("Durable worker completed"), "{body}");
    }

    /// A provider that writes a session page version while the worker's
    /// completion is in flight, i.e. after the worker's agent-page check and
    /// before its write. With `consolidated_by: agent` it stands in for a
    /// concurrent `memory_write_page(session_id)`.
    struct WritesSessionPageDuringCompletionLlm {
        wiki: Wiki,
        workspace_id: WorkspaceId,
        project_id: ProjectId,
        session_id: SessionId,
        frontmatter: serde_json::Value,
        body: &'static str,
    }

    impl LlmProvider for WritesSessionPageDuringCompletionLlm {
        fn name(&self) -> &'static str {
            "writes-session-page-during-completion"
        }

        fn model(&self) -> &str {
            "test"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { panic!("only the structured call is expected") })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                self.wiki
                    .write_page(WritePageRequest {
                        workspace_id: self.workspace_id,
                        project_id: self.project_id,
                        path: PagePath::new(format!("sessions/{}.md", self.session_id)).unwrap(),
                        frontmatter: self.frontmatter.clone(),
                        body: self.body.into(),
                        tier: Tier::Episodic,
                        pinned: false,
                        title: None,
                        admission_ctx: None,
                        author_id: None,
                        actor: ai_memory_core::ActorContext::anonymous(),
                        evidence: Vec::new(),
                        trust_class: None,
                    })
                    .await
                    .unwrap();
                Ok(serde_json::json!({
                    "title": "Compiled session",
                    "body_markdown": "Durable worker completed this session.",
                    "tags": ["test"]
                }))
            })
        }
    }

    /// The agent writes the session page while the worker's completion runs,
    /// after the worker found no agent page: the worker's conditional write
    /// backs off and the agent's page stays the latest version.
    #[tokio::test]
    async fn session_consolidation_worker_keeps_an_agent_page_written_during_the_completion() {
        let (_tmp, store, wiki, workspace_id, project_id, session_id) =
            session_with_written_page(serde_json::json!({"consolidated": true})).await;
        let llm = Arc::new(WritesSessionPageDuringCompletionLlm {
            wiki: wiki.clone(),
            workspace_id,
            project_id,
            session_id,
            frontmatter: serde_json::json!({"consolidated_by": "agent"}),
            body: "# Agent page\n\nWritten by the agent during the completion.",
        });
        let body = run_worker_once(&store, wiki, llm, workspace_id, project_id, session_id).await;
        assert!(body.contains("Written by the agent during"), "{body}");
    }

    /// Control: a version no agent wrote (a rule-based summary, a checkpoint)
    /// landing during the completion is still replaced by the worker's page,
    /// as before the write became conditional.
    #[tokio::test]
    async fn session_consolidation_worker_replaces_a_non_agent_page_written_during_the_completion()
    {
        let (_tmp, store, wiki, workspace_id, project_id, session_id) =
            session_with_written_page(serde_json::json!({"consolidated": true})).await;
        let llm = Arc::new(WritesSessionPageDuringCompletionLlm {
            wiki: wiki.clone(),
            workspace_id,
            project_id,
            session_id,
            frontmatter: serde_json::json!({"consolidated": true}),
            body: "# Rule-based page\n\nWritten by a rule-based writer during the completion.",
        });
        let body = run_worker_once(&store, wiki, llm, workspace_id, project_id, session_id).await;
        assert!(body.contains("Durable worker completed"), "{body}");
    }

    /// What the SessionEnd queue must do with a failure.
    #[derive(Clone, Copy)]
    enum QueueOutcome {
        /// The job settles terminal: no later claim ever returns it again.
        Terminal,
        /// The job keeps the bounded backoff: a claim past the first 30s
        /// backoff returns it as the next attempt.
        Requeued,
    }

    /// Run the real SessionEnd worker against a session whose structured LLM
    /// call fails with `failure`, and prove the queue settles the job as
    /// `outcome` after exactly `expected_calls` prompts.
    ///
    /// For [`QueueOutcome::Terminal`] the job settles with no
    /// `next_attempt_at` — a claim far enough in the future that a re-queued
    /// job (first backoff is 30s) would be claimable finds none — and no
    /// further prompt goes out. The settle window (5 × 100ms) is measured: a
    /// writer round-trip is millisecond-scale, so probing past it is
    /// deterministic for a single-row SQLite update. For
    /// [`QueueOutcome::Requeued`] that same future-clock claim returns the
    /// job as attempt 2.
    ///
    /// Either way the heuristic page the SessionEnd hook wrote before
    /// enqueuing is untouched.
    async fn session_end_worker_settles_as(
        failure: ConsolidationFailure,
        outcome: QueueOutcome,
        expected_calls: usize,
    ) {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let workspace_id = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let project_id = store
            .writer
            .get_or_create_project(workspace_id, "project", None)
            .await
            .unwrap();
        let session_id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: session_id,
                workspace_id,
                project_id,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: None,
                    session_id,
                    workspace_id,
                    project_id,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "finish".into(),
                    body: "end the session".into(),
                    importance: 8,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::default(),
            ))
            .await
            .unwrap();
        store.writer.end_session(session_id, None).await.unwrap();

        // The SessionEnd hook writes this heuristic page before enqueuing the
        // LLM job; a terminal failure must leave it exactly in place.
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let path = format!("sessions/{session_id}.md");
        write_test_page(
            &wiki,
            workspace_id,
            project_id,
            &path,
            "heuristic",
            Tier::Episodic,
        )
        .await;
        let heuristic_body = store
            .reader
            .page_body_by_ids(workspace_id, project_id, &path)
            .await
            .unwrap()
            .expect("the heuristic page was written")
            .body;
        store
            .writer
            .enqueue_session_consolidation(workspace_id, project_id, session_id)
            .await
            .unwrap();

        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let consolidator = Arc::new(Consolidator::new(
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            Arc::new(FailingConsolidationLlm {
                failure,
                calls: calls.clone(),
            }),
            workspace_id,
            project_id,
        ));
        let notify = Arc::new(tokio::sync::Notify::new());
        let completed = Arc::new(tokio::sync::Notify::new());
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run_session_consolidation_worker(
            store.writer.clone(),
            store.reader.clone(),
            consolidator,
            test_consolidation_cooldown(&store),
            notify.clone(),
            cancel.child_token(),
            completed.clone(),
        ));
        notify.notify_one();

        // The prompt must go out exactly `expected_calls` times. A transient
        // failure also spends the consolidator's own bounded inner retries
        // (2s apart) before the queue ever sees it, so allow for those.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while calls.load(Ordering::SeqCst) < expected_calls {
            assert!(
                std::time::Instant::now() < deadline,
                "worker never finished calling the LLM"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Let the writer settle the failure row, then probe with a clock 60s
        // ahead: a re-queued job (first backoff 30s) is claimable there, a
        // terminal row never is.
        match outcome {
            QueueOutcome::Terminal => {
                for _ in 0..5 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let probe_now = jiff::Timestamp::now().as_microsecond() + 60 * 1_000_000;
                    assert!(
                        store
                            .writer
                            .claim_session_consolidation(probe_now, probe_now - 10 * 60 * 1_000_000)
                            .await
                            .unwrap()
                            .is_none(),
                        "the failure must not re-queue the same prompt"
                    );
                    assert_eq!(
                        calls.load(Ordering::SeqCst),
                        expected_calls,
                        "no immediate replay or queue re-send of the same prompt"
                    );
                }
            }
            QueueOutcome::Requeued => {
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                let requeued = loop {
                    let probe_now = jiff::Timestamp::now().as_microsecond() + 60 * 1_000_000;
                    if let Some(job) = store
                        .writer
                        .claim_session_consolidation(probe_now, probe_now - 10 * 60 * 1_000_000)
                        .await
                        .unwrap()
                    {
                        break job;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "a failure a later attempt may clear must stay on the queue",
                    );
                    tokio::time::sleep(Duration::from_millis(50)).await;
                };
                assert_eq!(
                    requeued.attempts(),
                    2,
                    "the re-queued job must be the second attempt"
                );
            }
        }
        cancel.cancel();
        task.await.unwrap();
        let body = store
            .reader
            .page_body_by_ids(workspace_id, project_id, &path)
            .await
            .unwrap();
        assert_eq!(
            body.map(|page| page.body),
            Some(heuristic_body.clone()),
            "the heuristic page must survive a terminal failure untouched"
        );
    }

    // Mutation captured: treating a deterministic structured-response failure
    // like a transient one re-queues the same expensive prompt; the worker
    // must settle the job terminal after the single send.
    #[tokio::test]
    async fn session_end_worker_makes_malformed_json_and_unexpected_shape_terminal() {
        session_end_worker_settles_as(
            ConsolidationFailure::MalformedJson,
            QueueOutcome::Terminal,
            1,
        )
        .await;
        session_end_worker_settles_as(
            ConsolidationFailure::UnexpectedShape,
            QueueOutcome::Terminal,
            1,
        )
        .await;
    }

    // Mutation captured: removing either provider error from the terminal
    // queue set causes a second claim of the same truncated or empty output.
    #[tokio::test]
    async fn session_end_worker_makes_truncated_and_empty_output_terminal() {
        session_end_worker_settles_as(
            ConsolidationFailure::TruncatedResponse,
            QueueOutcome::Terminal,
            1,
        )
        .await;
        session_end_worker_settles_as(
            ConsolidationFailure::EmptyContent,
            QueueOutcome::Terminal,
            1,
        )
        .await;
    }

    /// A rejected credential and a malformed-request 4xx are deterministic:
    /// the identical prompt fails identically on every later attempt. Before
    /// the queue gate consulted `LlmError::is_transient` it hand-enumerated
    /// only the structured-response shapes, so one expired key burned the
    /// full attempt cap (5 prompts over ~7.5 minutes) per ended session and
    /// logged "queued for retry" four times on the way.
    #[tokio::test]
    async fn session_end_worker_makes_an_expired_key_and_a_4xx_terminal() {
        session_end_worker_settles_as(ConsolidationFailure::ExpiredAuth, QueueOutcome::Terminal, 1)
            .await;
        session_end_worker_settles_as(
            ConsolidationFailure::MalformedRequest,
            QueueOutcome::Terminal,
            1,
        )
        .await;
    }

    /// The other direction, which the polarity of the gate decides: a `429`
    /// never reached the model, so the queue must keep its bounded,
    /// backoff-scheduled retry. The consolidator spends its own three inner
    /// attempts first, then the queue re-queues the job as attempt 2.
    #[tokio::test]
    async fn session_end_worker_requeues_a_rate_limited_provider() {
        session_end_worker_settles_as(ConsolidationFailure::RateLimited, QueueOutcome::Requeued, 3)
            .await;
    }

    /// Serve's startup task records the link-scanner version once the
    /// repair finishes, and a shutdown before it starts records nothing so
    /// the next start runs it (#3041).
    #[tokio::test]
    async fn startup_link_index_repair_records_the_version_unless_cancelled() {
        let (_tmp, store, wiki, ws, first, _second) = two_project_wiki().await;
        write_test_page(&wiki, ws, first, "notes/a.md", "a", Tier::Semantic).await;
        let current = |store: &Store| {
            let writer = store.writer.clone();
            async move {
                writer
                    .repair_link_index(ai_memory_wiki::LINK_SCANNER_VERSION, 1, || true)
                    .await
                    .unwrap()
                    .already_current
            }
        };

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        spawn_link_index_repair(wiki.clone(), cancelled)
            .await
            .unwrap();
        assert!(!current(&store).await, "a cancelled pass records nothing");

        spawn_link_index_repair(wiki.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert!(
            current(&store).await,
            "the finished pass records the version"
        );
    }

    async fn two_project_wiki() -> (TempDir, Store, Wiki, WorkspaceId, ProjectId, ProjectId) {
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
        let first = store
            .writer
            .get_or_create_project(ws, "first", None)
            .await
            .unwrap();
        let second = store
            .writer
            .get_or_create_project(ws, "second", None)
            .await
            .unwrap();
        (tmp, store, wiki, ws, first, second)
    }

    async fn write_test_page(
        wiki: &Wiki,
        ws: WorkspaceId,
        project: ProjectId,
        path: &str,
        title: &str,
        tier: Tier,
    ) {
        wiki.write_page(WritePageRequest {
            workspace_id: ws,
            project_id: project,
            path: PagePath::new(path).unwrap(),
            frontmatter: serde_json::json!({"title": title}),
            body: format!("# {title}\n\nbody for {path}"),
            tier,
            pinned: false,
            title: Some(title.into()),
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn scheduled_maintenance_sweep_tick_covers_all_projects() {
        let (_tmp, store, wiki, ws, first, second) = two_project_wiki().await;
        for (project, name) in [(first, "first"), (second, "second")] {
            write_test_page(
                &wiki,
                ws,
                project,
                &format!("notes/{name}.md"),
                name,
                Tier::Episodic,
            )
            .await;
        }

        let decay = ai_memory_store::DecayParams {
            cold_threshold: 2.0,
            ..ai_memory_store::DecayParams::default()
        };
        let outcome = run_scheduled_sweep_tick(
            &store.reader,
            &store.writer,
            &wiki,
            &decay,
            0.0,
            ObservationRetention::default(),
            ai_memory_consolidate::LedgerRetention::default(),
            0,
            false,
            ai_memory_consolidate::ColdClusterDedup::default(),
            true,
        )
        .await
        .unwrap();

        assert_eq!(outcome.scopes, 2);
        assert_eq!(outcome.errors, 0);
        assert_eq!(outcome.candidates_evaluated, 2);
        assert_eq!(outcome.evicted, 2);
        for project in [first, second] {
            assert!(
                store
                    .reader
                    .decay_candidates(ws, project)
                    .await
                    .unwrap()
                    .is_empty(),
                "sweep should evict the eligible page in every project"
            );
        }
    }

    #[tokio::test]
    async fn scheduled_sweep_tick_refreshes_live_reader_planner_statistics() {
        let (_tmp, store, wiki, ws, proj, _second) = two_project_wiki().await;
        let sid = ai_memory_core::SessionId::new();
        store
            .writer
            .begin_session(ai_memory_core::NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    session_id: sid,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "seed".into(),
                    body: "seed needle".into(),
                    importance: 5,
                    occurred_at: None,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();

        let estimate_sql = "SELECT CAST(stat AS INTEGER) FROM sqlite_stat1 \
                            WHERE idx = 'idx_observations_project'";
        let plan_sql = "EXPLAIN QUERY PLAN \
                        SELECT COUNT(*) FROM observations_fts \
                        CROSS JOIN observations ON observations.rowid = observations_fts.rowid \
                        WHERE observations_fts MATCH 'needle'";

        {
            let conn = rusqlite::Connection::open(store.db_path()).unwrap();
            conn.execute_batch("ANALYZE observations;").unwrap();
        }

        // Prime `store.reader`'s pooled connection while `sqlite_stat1` records 1 row.
        let stale_plan: Vec<String> = store
            .reader
            .with_conn(move |conn| {
                let mut stmt = conn.prepare(plan_sql)?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(3))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert!(
            stale_plan.iter().any(|d| d.contains("SCAN observations")),
            "expected stale stats to scan observations, got {stale_plan:?}"
        );

        {
            let conn = rusqlite::Connection::open(store.db_path()).unwrap();
            conn.execute_batch(
                "WITH RECURSIVE copies(n) AS (
                     VALUES (1) UNION ALL SELECT n + 1 FROM copies WHERE n < 512
                 )
                 INSERT INTO observations (id, session_id, workspace_id, project_id, kind, title, body, created_at)
                 SELECT randomblob(16), session_id, workspace_id, project_id, kind, title, body, created_at
                 FROM observations CROSS JOIN copies;",
            )
            .unwrap();
        }

        let outcome = run_scheduled_sweep_tick(
            &store.reader,
            &store.writer,
            &wiki,
            &ai_memory_store::DecayParams::default(),
            0.0,
            ObservationRetention::default(),
            ai_memory_consolidate::LedgerRetention::default(),
            0,
            false,
            ai_memory_consolidate::ColdClusterDedup::default(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(outcome.errors, 0);

        let (estimate, fresh_plan): (i64, Vec<String>) = store
            .reader
            .with_conn(move |conn| {
                let est: i64 = conn.query_row(estimate_sql, [], |r| r.get(0))?;
                let mut stmt = conn.prepare(plan_sql)?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(3))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((est, rows))
            })
            .await
            .unwrap();
        assert!(estimate > 1, "expected refreshed estimate, got {estimate}");
        assert!(
            fresh_plan
                .iter()
                .any(|d| d.contains("SEARCH observations USING INTEGER PRIMARY KEY")),
            "expected rowid lookup after scheduled sweep tick, got {fresh_plan:?}"
        );
    }

    #[tokio::test]
    async fn forget_sweep_leaves_session_closure_to_the_configured_idle_tick() {
        for (idle_end_after_hours, expected_open) in [(0, false), (72, true)] {
            let (_tmp, store, wiki, ws, proj, _second) = two_project_wiki().await;
            let sid = SessionId::new();
            let now = jiff::Timestamp::now().as_microsecond();
            let last_activity = now - 49 * 3_600_000_000;
            store
                .writer
                .begin_session(NewSession {
                    id: sid,
                    workspace_id: ws,
                    project_id: proj,
                    agent_kind: AgentKind::Codex,
                    cwd: None,
                    actor_user: None,
                    occurred_at: Some(last_activity),
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();

            let tasks = start_maintenance_scheduler(
                MaintenanceSettings {
                    enabled: true,
                    forget_sweep_interval_secs: 1,
                    lint_interval_secs: 0,
                    lint_llm_interval_secs: 0,
                    embedding_backfill_interval_secs: 0,
                    reconcile_tombstones_deleted_pages: false,
                },
                AutoImproveSettings::default(),
                store.reader.clone(),
                store.writer.clone(),
                wiki,
                None,
                LlmProviders::default(),
                crate::config::DecaySettings::default(),
                crate::config::SessionsSettings {
                    idle_end_after_hours,
                },
                crate::config::DreamSettings::default(),
                ai_memory_consolidate::ActivityClock::default(),
                ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
                ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
                false,
                false,
                None,
                true,
                CancellationToken::new(),
            )
            .await;
            let swept = tokio::time::timeout(Duration::from_secs(10), async {
                while store
                    .reader
                    .maintenance_job_last_success(ai_memory_store::MaintenanceJob::ForgetSweep)
                    .await
                    .unwrap()
                    .is_none()
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await;
            for task in tasks {
                task.abort();
            }
            swept.expect("scheduled forget sweep completed");
            let open = store.reader.idle_open_sessions(now, 1).await.unwrap();
            assert_eq!(
                open.iter().any(|session| session.session_id == sid),
                expected_open,
                "idle_end_after_hours={idle_end_after_hours}",
            );
        }
    }

    #[tokio::test]
    async fn scheduled_maintenance_lint_tick_covers_all_projects() {
        let (_tmp, store, wiki, ws, first, second) = two_project_wiki().await;
        for project in [first, second] {
            write_test_page(
                &wiki,
                ws,
                project,
                "notes/a.md",
                "Duplicate",
                Tier::Semantic,
            )
            .await;
            write_test_page(
                &wiki,
                ws,
                project,
                "notes/b.md",
                "Duplicate",
                Tier::Semantic,
            )
            .await;
        }

        let panic_llm: Arc<dyn LlmProvider> = Arc::new(PanicLlm);
        let outcome = run_scheduled_lint_tick(
            &store.reader,
            &wiki,
            Some(&panic_llm),
            ai_memory_store::DecayParams::default(),
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
            ScheduledLintPass::Rules {
                keep_llm_findings: false,
            },
            &tokio::sync::Mutex::new(()),
        )
        .await
        .unwrap();

        assert_eq!(outcome.scopes, 2);
        assert_eq!(outcome.errors, 0);
        assert_eq!(outcome.findings, 2);
        for project in [first, second] {
            assert!(
                wiki.read_page(ws, project, &PagePath::new("_lint".to_string()).unwrap())
                    .is_err(),
                "lint reports are dated pages, not the directory itself"
            );
            let lint_pages = store
                .reader
                .decay_candidates(ws, project)
                .await
                .unwrap()
                .into_iter()
                .filter(|c| c.path.as_str().starts_with("_lint/"))
                .count();
            assert_eq!(lint_pages, 1, "lint should write one report per project");
        }
    }

    /// Reports one contradiction per structured call and counts the calls.
    struct ContradictingLlm(Arc<std::sync::atomic::AtomicUsize>);

    impl LlmProvider for ContradictingLlm {
        fn name(&self) -> &'static str {
            "contradicting"
        }

        fn model(&self) -> &str {
            "contradicting"
        }

        fn complete<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = LlmResult<ChatResponse>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { unreachable!("lint asks for structured output") })
        }

        fn complete_structured_raw<'life0, 'async_trait>(
            &'life0 self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> Pin<Box<dyn Future<Output = LlmResult<serde_json::Value>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                Ok(serde_json::json!({ "findings": [{
                    "kind": "contradiction",
                    "severity": "warning",
                    "message": "scheduled contradiction",
                    "pages": ["notes/a.md", "notes/b.md"],
                }]}))
            })
        }
    }

    async fn two_projects_with_knowledge() -> (TempDir, Store, Wiki, WorkspaceId, [ProjectId; 2]) {
        let (tmp, store, wiki, ws, first, second) = two_project_wiki().await;
        for project in [first, second] {
            for (path, title) in [("notes/a.md", "A"), ("notes/b.md", "B")] {
                write_test_page(&wiki, ws, project, path, title, Tier::Semantic).await;
            }
        }
        (tmp, store, wiki, ws, [first, second])
    }

    fn report_of(wiki: &Wiki, ws: WorkspaceId, project: ProjectId) -> String {
        wiki.read_page(ws, project, &PagePath::new("_lint/report.md").unwrap())
            .map(|page| page.body)
            .unwrap_or_default()
    }

    /// #2021: the LLM tick runs the contradiction pass once per project, and
    /// the rule tick that runs while it is on keeps those findings.
    #[tokio::test]
    async fn scheduled_llm_lint_tick_covers_all_projects_and_the_rule_tick_keeps_it() {
        let (_tmp, store, wiki, ws, projects) = two_projects_with_knowledge().await;
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let llm: Arc<dyn LlmProvider> = Arc::new(ContradictingLlm(calls.clone()));
        let turn = tokio::sync::Mutex::new(());
        let tick = |pass| {
            run_scheduled_lint_tick(
                &store.reader,
                &wiki,
                Some(&llm),
                ai_memory_store::DecayParams::default(),
                ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
                ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
                pass,
                &turn,
            )
        };

        // A tick waits while the other lint job holds the turn.
        let held = turn.lock().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(100), tick(ScheduledLintPass::Llm))
                .await
                .is_err()
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        drop(held);

        let outcome = tick(ScheduledLintPass::Llm).await.unwrap();
        assert_eq!(
            (outcome.scopes, outcome.errors, outcome.findings),
            (2, 0, 2)
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);

        let kept = tick(ScheduledLintPass::Rules {
            keep_llm_findings: true,
        })
        .await
        .unwrap();
        assert_eq!(kept.findings, 2);
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the rule tick never calls the provider"
        );
        for project in projects {
            assert!(report_of(&wiki, ws, project).contains("scheduled contradiction"));
        }

        let rules_only = tick(ScheduledLintPass::Rules {
            keep_llm_findings: false,
        })
        .await
        .unwrap();
        assert_eq!(rules_only.findings, 0);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn scheduled_lint_jobs_follow_both_intervals() {
        use ai_memory_store::MaintenanceJob::{LlmLint, RuleLint};
        let rules = |keep_llm_findings| ScheduledLintPass::Rules { keep_llm_findings };
        assert_eq!(
            scheduled_lint_jobs(86_400, 0),
            [(86_400, RuleLint, rules(false))]
        );
        assert_eq!(
            scheduled_lint_jobs(86_400, 604_800),
            [
                (86_400, RuleLint, rules(true)),
                (604_800, LlmLint, ScheduledLintPass::Llm)
            ]
        );
        assert_eq!(
            scheduled_lint_jobs(0, 604_800),
            [(604_800, LlmLint, ScheduledLintPass::Llm)]
        );
        assert!(scheduled_lint_jobs(0, 0).is_empty());
    }

    /// The LLM pass is opt-in and needs a lint provider; a zero-LLM server
    /// keeps the rule-based schedule (invariant #13).
    #[test]
    fn scheduled_llm_lint_needs_the_key_maintenance_and_a_provider() {
        assert_eq!(scheduled_llm_lint_interval(true, 604_800, true), 604_800);
        assert_eq!(scheduled_llm_lint_interval(true, 604_800, false), 0);
        assert_eq!(scheduled_llm_lint_interval(false, 604_800, true), 0);
        assert_eq!(scheduled_llm_lint_interval(true, 0, true), 0);
    }

    /// End to end through the scheduler: the LLM job persists its own
    /// cadence row, and the rule job is untouched when its interval is 0.
    /// Without a provider the same settings start no lint task at all.
    #[tokio::test(start_paused = true)]
    async fn scheduler_runs_the_llm_lint_job_only_with_a_provider() {
        let settings = MaintenanceSettings {
            enabled: true,
            forget_sweep_interval_secs: 0,
            lint_interval_secs: 0,
            lint_llm_interval_secs: 1,
            embedding_backfill_interval_secs: 0,
            reconcile_tombstones_deleted_pages: false,
        };
        let start = |store: &Store, wiki: Wiki, providers: LlmProviders| {
            start_maintenance_scheduler(
                settings.clone(),
                AutoImproveSettings::default(),
                store.reader.clone(),
                store.writer.clone(),
                wiki,
                None,
                providers,
                crate::config::DecaySettings::default(),
                crate::config::SessionsSettings::default(),
                crate::config::DreamSettings::default(),
                ai_memory_consolidate::ActivityClock::default(),
                ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
                ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
                false,
                false,
                None,
                true,
                CancellationToken::new(),
            )
        };

        let (_tmp, store, wiki, _ws, _projects) = two_projects_with_knowledge().await;
        let tasks = start(&store, wiki, LlmProviders::default()).await;
        // Only the hollow-project sweep.
        assert_eq!(tasks.len(), 1);
        for task in tasks {
            task.abort();
        }

        let (_tmp, store, wiki, ws, projects) = two_projects_with_knowledge().await;
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut providers = LlmProviders::default();
        providers
            .overrides
            .insert(LlmWorkload::Lint, Arc::new(ContradictingLlm(calls.clone())));
        let tasks = start(&store, wiki.clone(), providers).await;
        assert_eq!(tasks.len(), 2);
        // Step paused time past the startup delay (the 1s interval) until the
        // job's real store and wiki work completes.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while store
            .reader
            .maintenance_job_last_success(ai_memory_store::MaintenanceJob::LlmLint)
            .await
            .unwrap()
            .is_none()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "LLM lint never succeeded"
            );
            tokio::time::advance(Duration::from_millis(100)).await;
            tokio::task::yield_now().await;
        }
        for task in tasks {
            task.abort();
        }
        assert!(calls.load(std::sync::atomic::Ordering::SeqCst) >= 2);
        for project in projects {
            assert!(report_of(&wiki, ws, project).contains("scheduled contradiction"));
        }
        assert_eq!(
            store
                .reader
                .maintenance_job_last_success(ai_memory_store::MaintenanceJob::RuleLint)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn startup_and_periodic_embedding_backfills_share_one_worker() {
        let (_tmp, store, wiki, _ws, _first, _second) = two_project_wiki().await;
        let tasks = start_maintenance_scheduler(
            MaintenanceSettings {
                enabled: true,
                forget_sweep_interval_secs: 0,
                lint_interval_secs: 0,
                lint_llm_interval_secs: 0,
                embedding_backfill_interval_secs: 1,
                reconcile_tombstones_deleted_pages: false,
            },
            AutoImproveSettings::default(),
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            Some(Arc::new(SyntheticEmbedder::new(16))),
            LlmProviders::default(),
            crate::config::DecaySettings::default(),
            crate::config::SessionsSettings::default(),
            crate::config::DreamSettings::default(),
            ai_memory_consolidate::ActivityClock::default(),
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
            false,
            false,
            None,
            true,
            CancellationToken::new(),
        )
        .await;
        let task_count = tasks.len();
        for task in tasks {
            task.abort();
        }
        // The hollow-project sweep and a single embedding backfill worker.
        assert_eq!(task_count, 2);
    }

    #[tokio::test]
    async fn scheduled_maintenance_embedding_backfill_tick_covers_all_projects() {
        let (_tmp, store, wiki, ws, first, second) = two_project_wiki().await;
        for (project, name) in [(first, "first"), (second, "second")] {
            write_test_page(
                &wiki,
                ws,
                project,
                &format!("notes/{name}.md"),
                name,
                Tier::Semantic,
            )
            .await;
        }
        let embedder: Arc<dyn Embedder> = Arc::new(SyntheticEmbedder::new(16));

        let outcome =
            run_scheduled_embedding_backfill_tick(&store.reader, &store.writer, &wiki, &embedder)
                .await
                .unwrap();

        assert_eq!(outcome.scopes, 2);
        assert_eq!(outcome.errors, 0);
        assert_eq!(outcome.failed, 0);
        assert_eq!(outcome.embedded, 2);
        for project in [first, second] {
            let embedded = store
                .reader
                .embedded_page_ids(
                    ws,
                    project,
                    embedder.provider().to_string(),
                    embedder.model_identity(),
                    embedder.dim(),
                )
                .await
                .unwrap();
            assert_eq!(embedded.len(), 1, "each project should get embeddings");
        }
    }

    /// A tick that skipped every page and a tick that had nothing to do
    /// both embed zero pages. Without `skipped` in the completion line
    /// they are the same log entry, so a page being passed over every
    /// hour reads as a quiet, healthy scheduler (#509).
    #[tokio::test]
    async fn scheduled_embedding_tick_distinguishes_skipped_work_from_an_idle_pass() {
        let (_tmp, store, wiki, ws, first, second) = two_project_wiki().await;
        let embedder: Arc<dyn Embedder> = Arc::new(SyntheticEmbedder::new(16));

        let idle =
            run_scheduled_embedding_backfill_tick(&store.reader, &store.writer, &wiki, &embedder)
                .await
                .unwrap();
        assert_eq!(
            (idle.embedded, idle.skipped),
            (0, 0),
            "no pages yet: nothing embedded and nothing skipped"
        );

        for (project, name) in [(first, "first"), (second, "second")] {
            write_test_page(
                &wiki,
                ws,
                project,
                &format!("notes/{name}.md"),
                name,
                Tier::Semantic,
            )
            .await;
        }

        let first_pass =
            run_scheduled_embedding_backfill_tick(&store.reader, &store.writer, &wiki, &embedder)
                .await
                .unwrap();
        assert_eq!((first_pass.embedded, first_pass.skipped), (2, 0));

        let second_pass =
            run_scheduled_embedding_backfill_tick(&store.reader, &store.writer, &wiki, &embedder)
                .await
                .unwrap();
        assert_eq!(
            (second_pass.embedded, second_pass.failed),
            (0, 0),
            "the work is done, so the tick embeds nothing"
        );
        assert_eq!(
            second_pass.skipped, 2,
            "but it must still say it passed over two pages, or it is              indistinguishable from the idle tick above"
        );
    }

    #[test]
    fn host_allowed_accepts_host_with_port() {
        let allowed = vec!["127.0.0.1".to_string(), "localhost".to_string()];
        assert!(host_allowed("127.0.0.1:49374", &allowed));
        assert!(host_allowed("localhost", &allowed));
    }

    #[test]
    fn host_allowed_rejects_unknown_host() {
        let allowed = vec!["127.0.0.1".to_string()];
        assert!(!host_allowed("evil.example:49374", &allowed));
    }

    #[test]
    fn host_without_port_handles_ipv6_loopback() {
        assert_eq!(host_without_port("[::1]:49374"), "::1");
    }

    fn browser_headers(pairs: &[(&'static str, &'static str)]) -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::HOST, "127.0.0.1:49374".parse().unwrap());
        for (name, value) in pairs {
            headers.insert(*name, value.parse().unwrap());
        }
        headers
    }

    #[test]
    fn cross_origin_browser_request_detection() {
        for (pairs, cross) in [
            // Hooks, the CLI and MCP clients send neither header.
            (&[][..], false),
            (&[("sec-fetch-mode", "cors")][..], false),
            (&[("sec-fetch-site", "same-origin")][..], false),
            (&[("sec-fetch-site", "none")][..], false),
            (&[("origin", "http://127.0.0.1:49374")][..], false),
            (
                &[
                    ("origin", "http://127.0.0.1:49374"),
                    ("sec-fetch-site", "same-origin"),
                ][..],
                false,
            ),
            (&[("sec-fetch-site", "cross-site")][..], true),
            (&[("sec-fetch-site", "same-site")][..], true),
            (&[("origin", "https://evil.example")][..], true),
            (&[("origin", "http://localhost:49374")][..], true),
            (&[("origin", "null")][..], true),
            // Fetch metadata decides over a forged-looking Origin and vice versa.
            (
                &[
                    ("origin", "http://127.0.0.1:49374"),
                    ("sec-fetch-site", "cross-site"),
                ][..],
                true,
            ),
        ] {
            assert_eq!(
                is_cross_origin_browser_request(&browser_headers(pairs)),
                cross,
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn non_script_browser_request_detection() {
        for (pairs, refused) in [
            // No fetch metadata (hooks, CLI, MCP clients): the origin check decides.
            (&[][..], false),
            (&[("sec-fetch-site", "same-origin")][..], false),
            // Script fetch()/XHR, as the web UI sends.
            (&[("sec-fetch-dest", "empty")][..], false),
            (&[("sec-fetch-dest", "EMPTY")][..], false),
            (
                &[
                    ("sec-fetch-site", "same-origin"),
                    ("sec-fetch-dest", "empty"),
                ][..],
                false,
            ),
            // Images, navigations, frames: refused even same-origin or `none`.
            (&[("sec-fetch-dest", "image")][..], true),
            (&[("sec-fetch-dest", "document")][..], true),
            (&[("sec-fetch-dest", "iframe")][..], true),
            (
                &[
                    ("sec-fetch-site", "same-origin"),
                    ("sec-fetch-dest", "image"),
                ][..],
                true,
            ),
            (
                &[("sec-fetch-site", "none"), ("sec-fetch-dest", "document")][..],
                true,
            ),
            (&[("sec-fetch-dest", "")][..], true),
        ] {
            assert_eq!(
                is_non_script_browser_request(&browser_headers(pairs)),
                refused,
                "{pairs:?}"
            );
        }
        let mut headers = browser_headers(&[]);
        headers.insert(
            "sec-fetch-dest",
            axum::http::HeaderValue::from_bytes(b"emp\xffty").unwrap(),
        );
        assert!(is_non_script_browser_request(&headers), "non-UTF-8 dest");
    }

    #[tokio::test]
    async fn cross_origin_browser_guard_applies_only_without_auth() {
        use tower::ServiceExt as _;

        let send = |auth_enabled: bool, pairs: &'static [(&'static str, &'static str)]| async move {
            let app = refuse_cross_origin_browser_requests(
                axum::Router::new().route("/handoff", axum::routing::get(|| async { "claimed" })),
                auth_enabled,
            );
            let mut request = Request::builder()
                .uri("/handoff")
                .header(header::HOST, "127.0.0.1:49374");
            for (name, value) in pairs {
                request = request.header(*name, *value);
            }
            app.oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status()
        };
        // Attack: an `<img src>` from a foreign page, auth off.
        assert_eq!(
            send(false, &[("sec-fetch-site", "cross-site")]).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(false, &[("origin", "https://evil.example")]).await,
            StatusCode::FORBIDDEN
        );
        // Attack: a same-origin image or a navigation from outside the browser.
        assert_eq!(
            send(
                false,
                &[
                    ("sec-fetch-site", "same-origin"),
                    ("sec-fetch-dest", "image")
                ]
            )
            .await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(
                false,
                &[("sec-fetch-site", "none"), ("sec-fetch-dest", "document")]
            )
            .await,
            StatusCode::FORBIDDEN
        );
        // Controls: a hook-style request, and the web UI's same-origin call.
        assert_eq!(send(false, &[]).await, StatusCode::OK);
        assert_eq!(
            send(false, &[("sec-fetch-site", "same-origin")]).await,
            StatusCode::OK
        );
        assert_eq!(
            send(
                false,
                &[
                    ("sec-fetch-site", "same-origin"),
                    ("sec-fetch-dest", "empty")
                ]
            )
            .await,
            StatusCode::OK
        );
        // With auth on, the bearer gate decides; this layer stays out of it.
        assert_eq!(
            send(true, &[("sec-fetch-site", "cross-site")]).await,
            StatusCode::OK
        );
        assert_eq!(
            send(
                true,
                &[
                    ("sec-fetch-site", "same-origin"),
                    ("sec-fetch-dest", "document")
                ]
            )
            .await,
            StatusCode::OK
        );
    }

    #[test]
    fn loopback_host_detection() {
        for (host, loopback) in [
            ("127.0.0.1:49374", true),
            ("127.0.0.1", true),
            ("127.8.9.10:49374", true),
            ("[::1]:49374", true),
            ("localhost:49374", true),
            ("LOCALHOST", true),
            ("ai-memory.localhost:49374", true),
            ("a.b.LocalHost", true),
            // Not potentially trustworthy to a browser: no fetch metadata.
            ("192.168.1.20:49374", false),
            ("10.0.0.5", false),
            ("0.0.0.0:49374", false),
            ("host.docker.internal:49374", false),
            ("memory.lan:49374", false),
            ("[::ffff:127.0.0.1]:49374", false),
            ("notlocalhost:49374", false),
            ("localhost.evil.example", false),
            (".localhost", false),
            ("", false),
        ] {
            assert_eq!(is_loopback_host(host), loopback, "{host:?}");
        }
    }

    #[test]
    fn handoff_fetch_client_marker_decision() {
        use axum::http::Method;

        let headers = |host: &'static str, marker: Option<&'static str>| {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(header::HOST, host.parse().unwrap());
            if let Some(marker) = marker {
                headers.insert(CLIENT_MARKER_HEADER, marker.parse().unwrap());
            }
            headers
        };
        for (method, path, host, marker, refused) in [
            // Attack: an `<img>` to a LAN host carries no fetch metadata.
            (Method::GET, "/handoff", "192.168.1.20:49374", None, true),
            (Method::HEAD, "/handoff", "192.168.1.20:49374", None, true),
            (
                Method::GET,
                "/handoff",
                "host.docker.internal:49374",
                None,
                true,
            ),
            (Method::GET, "/handoff", "memory.lan", Some(""), true),
            // Controls: a current hook names itself on any host.
            (
                Method::GET,
                "/handoff",
                "192.168.1.20:49374",
                Some("hook"),
                false,
            ),
            (
                Method::GET,
                "/handoff",
                "memory.lan",
                Some("hook-sh"),
                false,
            ),
            // Loopback: browsers send fetch metadata there, and hooks staged
            // before the marker existed must keep working.
            (Method::GET, "/handoff", "127.0.0.1:49374", None, false),
            (Method::GET, "/handoff", "localhost:49374", None, false),
            (Method::GET, "/handoff", "[::1]:49374", None, false),
            // Other routes and methods are not the state-changing GET.
            (Method::POST, "/hook", "192.168.1.20:49374", None, false),
            (
                Method::GET,
                "/admin/handoffs",
                "192.168.1.20:49374",
                None,
                false,
            ),
            (Method::GET, "/handoff/x", "192.168.1.20:49374", None, false),
            (Method::POST, "/handoff", "192.168.1.20:49374", None, false),
        ] {
            assert_eq!(
                handoff_fetch_lacks_client_marker(&method, path, &headers(host, marker)),
                refused,
                "{method} {path} host={host} marker={marker:?}"
            );
        }
        // A plain-HTTP proxy that rewrites `Host` to loopback: the browser
        // behind it addressed a non-loopback origin and sent no metadata.
        // Each of these alone marks a request as proxied.
        for name in [
            "Forwarded",
            "X-Forwarded-For",
            "X-Forwarded-Host",
            "X-Forwarded-Proto",
            "X-Forwarded-Server",
            "X-Forwarded-Port",
            "X-Original-Forwarded-For",
            "X-Real-IP",
            "X-Client-IP",
            "CF-Connecting-IP",
            "True-Client-IP",
            "Via",
        ] {
            assert!(
                PROXY_HEADERS.contains(&name.to_ascii_lowercase().as_str()),
                "{name}"
            );
        }
        for proxy_header in PROXY_HEADERS {
            let mut proxied = headers("127.0.0.1:49374", None);
            proxied.insert(proxy_header, "203.0.113.7".parse().unwrap());
            assert!(
                handoff_fetch_lacks_client_marker(&Method::GET, "/handoff", &proxied),
                "{proxy_header} without the marker"
            );
            proxied.insert(CLIENT_MARKER_HEADER, "hook".parse().unwrap());
            assert!(
                !handoff_fetch_lacks_client_marker(&Method::GET, "/handoff", &proxied),
                "{proxy_header} with the marker"
            );
        }
        let mut no_host = axum::http::HeaderMap::new();
        assert!(handoff_fetch_lacks_client_marker(
            &Method::GET,
            "/handoff",
            &no_host
        ));
        no_host.insert(CLIENT_MARKER_HEADER, "hook".parse().unwrap());
        assert!(!handoff_fetch_lacks_client_marker(
            &Method::GET,
            "/handoff",
            &no_host
        ));
    }

    #[tokio::test]
    async fn handoff_client_marker_guard_on_lan_hosts_and_under_a_base_path() {
        use tower::ServiceExt as _;

        let send = |auth_enabled: bool,
                    base: &'static str,
                    host: &'static str,
                    marker: Option<&'static str>| async move {
            let guarded = refuse_cross_origin_browser_requests(
                axum::Router::new().route("/handoff", axum::routing::get(|| async { "claimed" })),
                auth_enabled,
            );
            let app = if base.is_empty() {
                guarded
            } else {
                axum::Router::new().nest(base, guarded)
            };
            let mut request = Request::builder()
                .uri(format!("{base}/handoff?workspace=w&project=p"))
                .header(header::HOST, host);
            if let Some(marker) = marker {
                request = request.header(CLIENT_MARKER_HEADER, marker);
            }
            let response = app
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&body).into_owned())
        };
        for base in ["", "/memory"] {
            // Attack: no metadata, no Origin, no marker, LAN host.
            let (status, body) = send(false, base, "192.168.1.20:49374", None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "base={base:?}");
            assert!(
                body.contains("install-hooks") && body.contains("AI_MEMORY_AUTH_TOKEN"),
                "the refusal must name both remedies: {body}"
            );
            // Control: the same request from a current hook.
            assert_eq!(
                send(false, base, "192.168.1.20:49374", Some("hook")).await,
                (StatusCode::OK, "claimed".to_string()),
                "base={base:?}"
            );
            // Legacy hook on a loopback install.
            assert_eq!(
                send(false, base, "127.0.0.1:49374", None).await.0,
                StatusCode::OK,
                "base={base:?}"
            );
            // Auth on: the bearer gate decides.
            assert_eq!(
                send(true, base, "192.168.1.20:49374", None).await.0,
                StatusCode::OK,
                "base={base:?}"
            );
        }
    }

    #[test]
    fn web_ui_dir_requires_enable_web() {
        let ui = TempDir::new().unwrap();
        std::fs::write(ui.path().join("index.html"), "custom ui").unwrap();

        let err = validate_web_ui_args(false, Some(ui.path())).unwrap_err();
        assert!(
            err.to_string()
                .contains("--web-ui-dir requires --enable-web"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn web_ui_dir_must_be_directory() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("index.html");
        std::fs::write(&file, "custom ui").unwrap();

        let err = validate_web_ui_args(true, Some(&file)).unwrap_err();
        assert!(
            err.to_string().contains("--web-ui-dir is not a directory"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn web_ui_dir_must_include_index_html() {
        let ui = TempDir::new().unwrap();

        let err = validate_web_ui_args(true, Some(ui.path())).unwrap_err();
        assert!(
            err.to_string()
                .contains("--web-ui-dir is missing index.html"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn valid_web_ui_dir_passes_validation() {
        let ui = TempDir::new().unwrap();
        std::fs::write(ui.path().join("index.html"), "custom ui").unwrap();

        validate_web_ui_args(true, Some(ui.path())).unwrap();
    }

    #[test]
    fn human_mode_does_not_require_root_bearer() {
        let auth = AuthSettings {
            token_pepper: Some("pepper".into()),
            bearer_token: None,
            ..AuthSettings::default()
        };
        assert!(validate_existing_users_auth(true, false, true, &auth).is_ok());
    }

    #[tokio::test]
    async fn machine_identity_remains_authenticated_with_web_disabled_and_expired_keys() {
        use ai_memory_core::{ApiCredentialId, NewUser, UserRole};
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let web = split_web_routers(
            false,
            store.reader.clone(),
            wiki,
            WebMountSpec {
                enable_api: false,
                web_ui_dir: None,
                cors_origins: &[],
                web_slug: "/web",
                base_href: "/web/",
                base_path: "",
                trusted_proxy_identity: false,
                recall: ai_memory_web::Recall::default(),
                runtime: None,
                health: None,
            },
        )
        .unwrap();
        let pepper = ai_memory_store::TokenPepper::new("identity-mount-test");
        let user = store
            .writer
            .create_human_user(
                NewUser {
                    username: "alice".into(),
                    name: None,
                    email: None,
                },
                UserRole::User,
                None,
                false,
            )
            .await
            .unwrap();
        let id = ApiCredentialId::new();
        store
            .writer
            .create_api_credential(
                id,
                user,
                "test".into(),
                ai_memory_store::hash_token("expired-test-token", &pepper),
                None,
            )
            .await
            .unwrap();
        let auth = Arc::new(
            AuthState::new(Some("root-test-token".into())).with_multiuser(
                pepper,
                store.reader.clone(),
                store.writer.clone(),
            ),
        );
        let app = mount_machine_routes(
            axum::Router::new(),
            axum::Router::new(),
            store.reader.clone(),
            auth,
        )
        .merge(web.protected)
        .merge(web.public);
        for (token, status) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some("invalid-test-token"), StatusCode::UNAUTHORIZED),
            (Some("root-test-token"), StatusCode::OK),
            (Some("expired-test-token"), StatusCode::OK),
        ] {
            let mut request = Request::builder().uri("/identity");
            if let Some(token) = token {
                request = request.header("authorization", format!("Bearer {token}"));
            }
            assert_eq!(
                app.clone()
                    .oneshot(request.body(Body::empty()).unwrap())
                    .await
                    .unwrap()
                    .status(),
                status
            );
        }
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute(
            "UPDATE api_credentials SET expires_at = 1 WHERE id = ?1",
            [id.as_bytes()],
        )
        .unwrap();
        assert_eq!(
            app.oneshot(
                Request::builder()
                    .uri("/identity")
                    .header("authorization", "Bearer expired-test-token")
                    .body(Body::empty())
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn machine_router_allows_database_user_to_finalize_own_open_session() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone())
            .unwrap()
            .with_store_reader(store.reader.clone());
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "target", None)
            .await
            .unwrap();
        let pepper = ai_memory_store::TokenPepper::new("open-sessions-mount-test");
        let alice_id = store
            .writer
            .create_human_user(
                NewUser {
                    username: "alice".into(),
                    name: None,
                    email: None,
                },
                ai_memory_core::UserRole::User,
                None,
                false,
            )
            .await
            .unwrap();
        let bob_id = store
            .writer
            .create_human_user(
                NewUser {
                    username: "bob".into(),
                    name: None,
                    email: None,
                },
                ai_memory_core::UserRole::User,
                None,
                false,
            )
            .await
            .unwrap();
        let alice_key = ai_memory_store::generate_api_key().unwrap();
        let bob_key = ai_memory_store::generate_api_key().unwrap();
        for (uid, key) in [(alice_id, &alice_key), (bob_id, &bob_key)] {
            store
                .writer
                .create_api_credential(
                    ApiCredentialId::new(),
                    uid,
                    "test".into(),
                    ai_memory_store::hash_token(key, &pepper),
                    None,
                )
                .await
                .unwrap();
        }
        let alice_session = ai_memory_core::SessionId::new();
        let bob_session = ai_memory_core::SessionId::new();
        for (sid, owner) in [(alice_session, "user:alice"), (bob_session, "user:bob")] {
            store
                .writer
                .begin_session(ai_memory_core::NewSession {
                    occurred_at: None,
                    id: sid,
                    workspace_id: ws,
                    project_id: proj,
                    agent_kind: ai_memory_core::AgentKind::AntigravityCli,
                    cwd: Some(tmp.path().to_path_buf()),
                    actor_user: Some(owner.into()),
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
        }

        let auth = Arc::new(
            AuthState::new(Some("root-test-token".into())).with_multiuser(
                pepper.clone(),
                store.reader.clone(),
                store.writer.clone(),
            ),
        );
        let machine = mount_machine_routes(
            axum::Router::new(),
            axum::Router::new().route(
                "/hook/batch",
                axum::routing::post(|| async {
                    axum::Json(serde_json::json!({
                        "accepted": 1,
                        "results": [{"index": 0, "outcome": "stored"}]
                    }))
                }),
            ),
            store.reader.clone(),
            auth.clone(),
        );
        let home_str = tmp.path().to_string_lossy().into_owned();
        let admin = ai_memory_mcp::admin::admin_router(AdminState {
            compact_jobs: Default::default(),
            ingest_metrics: Default::default(),
            mcp_metrics: Default::default(),
            writer: store.writer.clone(),
            reader: store.reader.clone(),
            wiki,
            llm_providers: ai_memory_llm::LlmProviders::default(),
            auto_improve_require_approval: false,
            auto_improve_require_approval_prefixes: Vec::new(),
            auto_improve_review_config: Default::default(),
            embedder: None,
            provider_health: Default::default(),
            decay_params: Default::default(),
            contradiction_band_min: 0.72,
            contradiction_band_max: 0.85,
            data_dir: tmp.path().to_path_buf(),
            db_path: store.db_path().to_path_buf(),
            bind: "127.0.0.1:0".into(),
            home_dir: Some(home_str.clone()),
            bootstrap_gate: ai_memory_mcp::BootstrapGate::default(),
            token_pepper: Some(pepper),
            active_project: ai_memory_core::ActiveProject::new(),
            scope_invalidator: None,
            trusted_proxy_identity: false,
        })
        .layer(axum::middleware::from_fn_with_state(
            auth,
            ai_memory_mcp::require_dual_auth,
        ));
        let app = machine.merge(admin);

        // /admin/open-sessions stays root-only for DB users in multi-user mode.
        let admin_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/admin/open-sessions?workspace=default&project=target&agent=antigravity-cli")
                    .header("authorization", format!("Bearer {alice_key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(admin_resp.status(), StatusCode::FORBIDDEN);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let make_args = |all_owners: bool| crate::cli::FinalizeSessionArgs {
            agent: ai_memory_core::AgentKind::AntigravityCli,
            workspace: Some("default".into()),
            project: Some("target".into()),
            all_owners,
            all: true,
            session_id: None,
            reopen: false,
            json: false,
        };

        let mut alice_cfg = Config {
            data_dir: tmp.path().to_path_buf(),
            home_dir: Some(home_str.clone()),
            server_url: server_url.clone(),
            ..Config::default()
        };
        alice_cfg.auth.bearer_token = Some(alice_key);
        let (_, _, finalized) =
            super::super::finalize_session::finalize(&alice_cfg, &make_args(false))
                .await
                .expect("database user must finalize their own open sessions");
        assert_eq!(finalized, vec![alice_session.to_string()]);

        // --all-owners stays root-only in multi-user mode.
        let err = super::super::finalize_session::finalize(&alice_cfg, &make_args(true))
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("403"),
            "all_owners must be refused for DB user, got: {err:#}"
        );

        // Control: root can finalize across all owners.
        let mut root_cfg = Config {
            data_dir: tmp.path().to_path_buf(),
            home_dir: Some(home_str),
            server_url,
            ..Config::default()
        };
        root_cfg.auth.bearer_token = Some("root-test-token".into());
        let (_, _, finalized_all) =
            super::super::finalize_session::finalize(&root_cfg, &make_args(true))
                .await
                .expect("root must be allowed to finalize across all owners");
        assert!(finalized_all.contains(&alice_session.to_string()));
        assert!(finalized_all.contains(&bob_session.to_string()));

        server.abort();
    }

    #[tokio::test]
    async fn api_only_mode_keeps_data_authenticated_and_web_absent() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let web = split_web_routers(
            false,
            store.reader.clone(),
            wiki,
            WebMountSpec {
                enable_api: true,
                web_ui_dir: None,
                cors_origins: &[],
                web_slug: "/web",
                base_href: "/web/",
                base_path: "",
                trusted_proxy_identity: false,
                recall: ai_memory_web::Recall::default(),
                runtime: None,
                health: None,
            },
        )
        .unwrap();
        assert!(web.html_auth.is_none());
        let auth = Arc::new(AuthState::new(Some("secret".to_string())));
        let router = apply_host_layer(
            web.public
                .merge(web.protected.layer(axum::middleware::from_fn_with_state(
                    auth,
                    require_dual_auth,
                ))),
            vec!["localhost".to_string()],
        );

        let unauthenticated = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header("Host", "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

        let authenticated = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header("Host", "localhost")
                    .header("Authorization", "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(authenticated.status(), StatusCode::OK);

        let absent_web = router
            .oneshot(
                Request::builder()
                    .uri("/web")
                    .header("Host", "localhost")
                    .header("Authorization", "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(absent_web.status(), StatusCode::NOT_FOUND);
    }

    /// A browser sends a CORS preflight without credentials. With dual auth
    /// wrapping the `/api/v1` CORS policy, every preflight from an operator's
    /// configured origin got 401 and no cross-origin client could call the
    /// API at all. The policy must sit outside auth, scoped to `/api/v1`,
    /// while every real request is still authenticated.
    #[tokio::test]
    async fn api_cors_preflight_is_answered_outside_auth_and_only_on_api_v1() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let origins = ["https://app.example.com".to_string()];
        let web = split_web_routers(
            true,
            store.reader.clone(),
            wiki,
            WebMountSpec {
                enable_api: true,
                web_ui_dir: None,
                cors_origins: &origins,
                web_slug: "/web",
                base_href: "/web/",
                base_path: "",
                trusted_proxy_identity: false,
                recall: ai_memory_web::Recall::default(),
                runtime: None,
                health: None,
            },
        )
        .unwrap();
        let auth = Arc::new(AuthState::new(Some("secret".to_string())));
        let html_auth = web
            .html_auth
            .expect("builtin wiki mount must return html_auth");
        let router = apply_host_layer(
            layer_protected_web(web.protected, auth, html_auth, web.api_cors),
            vec!["localhost".to_string()],
        );
        let send = |method: &str, uri: &str, origin: &str, bearer: bool| {
            let mut req = Request::builder()
                .method(method)
                .uri(uri)
                .header("Host", "localhost")
                .header(header::ORIGIN, origin);
            if method == "OPTIONS" {
                req = req
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                    .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "authorization");
            }
            if bearer {
                req = req.header(header::AUTHORIZATION, "Bearer secret");
            }
            router.clone().oneshot(req.body(Body::empty()).unwrap())
        };
        let allowed = |resp: &axum::response::Response| {
            resp.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let app = "https://app.example.com";

        let preflight = send("OPTIONS", "/api/v1/projects", app, false)
            .await
            .unwrap();
        assert!(
            preflight.status().is_success(),
            "preflight refused: {}",
            preflight.status()
        );
        assert_eq!(allowed(&preflight).as_deref(), Some(app));
        assert_eq!(
            preflight.headers()[header::ACCESS_CONTROL_ALLOW_CREDENTIALS],
            "true"
        );

        // The real request is still authenticated, and its refusal is
        // readable by the calling page.
        let anonymous = send("GET", "/api/v1/projects", app, false).await.unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(allowed(&anonymous).as_deref(), Some(app));
        let signed = send("GET", "/api/v1/projects", app, true).await.unwrap();
        assert_eq!(signed.status(), StatusCode::OK);
        assert_eq!(allowed(&signed).as_deref(), Some(app));

        // An unlisted origin gets no grant, before or after auth.
        let foreign = "https://evil.example";
        let preflight = send("OPTIONS", "/api/v1/projects", foreign, false)
            .await
            .unwrap();
        assert_eq!(allowed(&preflight), None);
        let signed = send("GET", "/api/v1/projects", foreign, true)
            .await
            .unwrap();
        assert_eq!(allowed(&signed), None);

        // `/web` stays CORS-free and behind auth.
        let preflight = send("OPTIONS", "/web", app, false).await.unwrap();
        assert_eq!(preflight.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(allowed(&preflight), None);
        let signed = send("GET", "/web", app, true).await.unwrap();
        assert_eq!(signed.status(), StatusCode::OK);
        assert_eq!(allowed(&signed), None);
    }

    #[tokio::test]
    async fn web_routes_are_inside_auth_layer() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let web = split_web_routers(
            true,
            store.reader.clone(),
            wiki,
            WebMountSpec {
                enable_api: false,
                web_ui_dir: None,
                cors_origins: &[],
                web_slug: "/web",
                base_href: "/web/",
                base_path: "",
                trusted_proxy_identity: false,
                recall: ai_memory_web::Recall::default(),
                runtime: None,
                health: None,
            },
        )
        .unwrap();
        let auth = Arc::new(AuthState::new(Some("secret".to_string())));
        let html_auth = web
            .html_auth
            .expect("builtin wiki mount must return html_auth");
        let router = apply_host_layer(
            web.public.merge(
                web.protected
                    .layer(axum::middleware::from_fn_with_state(
                        auth,
                        require_dual_auth,
                    ))
                    .layer(axum::middleware::from_fn_with_state(
                        html_auth,
                        html_auth_redirect_mw,
                    )),
            ),
            vec!["localhost".to_string()],
        );

        // Non-HTML clients still see JSON 401.
        let json_401 = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/web")
                    .header("Host", "localhost")
                    .header("Accept", "application/json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(json_401.status(), StatusCode::UNAUTHORIZED);

        // With a bearer and no human accounts there is no login form that
        // could succeed, so a browser navigation gets the Basic challenge,
        // not a redirect to the login page.
        let html_challenge = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/web")
                    .header("Host", "localhost")
                    .header("Accept", "text/html")
                    .header("sec-fetch-dest", "document")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(html_challenge.status(), StatusCode::UNAUTHORIZED);
        assert!(html_challenge.headers().get(header::LOCATION).is_none());
        let challenge = html_challenge
            .headers()
            .get(header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(challenge.starts_with("Basic "), "challenge: {challenge}");

        // The token as the Basic password opens the wiki.
        use base64::Engine as _;
        let basic = base64::engine::general_purpose::STANDARD.encode("root:secret");
        let signed_in = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/web")
                    .header("Host", "localhost")
                    .header("Accept", "text/html")
                    .header("sec-fetch-dest", "document")
                    .header("Authorization", format!("Basic {basic}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(signed_in.status(), StatusCode::OK);

        // Login HTML is public (no auth).
        let login = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/web/login")
                    .header("Host", "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::OK);
        let body = axum::body::to_bytes(login.into_body(), 64 * 1024)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains("Sign in"), "login page body: {html}");
        assert!(
            html.contains("ai-memory-base-path"),
            "inject base-path meta"
        );

        // Change-password HTML is public (must_change_password flow).
        let change = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/web/change-password")
                    .header("Host", "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(change.status(), StatusCode::OK);
        let change_body = axum::body::to_bytes(change.into_body(), 64 * 1024)
            .await
            .unwrap();
        let change_html = std::str::from_utf8(&change_body).unwrap();
        assert!(
            change_html.contains("Change password"),
            "change-password page body: {change_html}"
        );

        // `/api/v1` stays JSON even with an HTML Accept header.
        let api = router
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header("Host", "localhost")
                    .header("Accept", "text/html")
                    .header("sec-fetch-dest", "document")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(api.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn custom_spa_is_public_while_api_stays_authenticated() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let ui = TempDir::new().unwrap();
        std::fs::write(
            ui.path().join("index.html"),
            "<html><body>spa</body></html>",
        )
        .unwrap();
        let web = split_web_routers(
            true,
            store.reader.clone(),
            wiki,
            WebMountSpec {
                enable_api: false,
                web_ui_dir: Some(ui.path()),
                cors_origins: &[],
                web_slug: "/web",
                base_href: "/web/",
                base_path: "",
                trusted_proxy_identity: false,
                recall: ai_memory_web::Recall::default(),
                runtime: None,
                health: None,
            },
        )
        .unwrap();
        let auth = Arc::new(AuthState::new(Some("secret".to_string())));
        let router = apply_host_layer(
            web.public
                .merge(web.protected.layer(axum::middleware::from_fn_with_state(
                    auth,
                    require_dual_auth,
                ))),
            vec!["localhost".to_string()],
        );

        let spa = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/web")
                    .header("Host", "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(spa.status(), StatusCode::OK);

        let api = router
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header("Host", "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(api.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn custom_spa_root_fallback_preserves_host_owned_routes() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let ui = TempDir::new().unwrap();
        std::fs::write(
            ui.path().join("index.html"),
            "<html><head></head><body>root spa shell</body></html>",
        )
        .unwrap();
        let web = split_web_routers(
            true,
            store.reader.clone(),
            wiki,
            WebMountSpec {
                enable_api: false,
                web_ui_dir: Some(ui.path()),
                cors_origins: &[],
                web_slug: "/",
                base_href: "/",
                base_path: "",
                trusted_proxy_identity: false,
                recall: ai_memory_web::Recall::default(),
                runtime: None,
                health: None,
            },
        )
        .unwrap();

        let mut protected_host = axum::Router::new();
        for path in [
            "/admin/status",
            "/mcp",
            "/hook",
            "/handoff",
            "/workstream/runs",
        ] {
            protected_host = protected_host.route(
                path,
                axum::routing::any(|| async { StatusCode::UNAUTHORIZED }),
            );
        }
        let public_auth = axum::Router::new().route(
            "/auth/login",
            axum::routing::post(|| async { StatusCode::NO_CONTENT }),
        );
        let auth = Arc::new(AuthState::new(Some("secret".to_string())));
        let router = protected_host
            .merge(public_auth)
            .merge(web.protected.layer(axum::middleware::from_fn_with_state(
                auth,
                require_dual_auth,
            )))
            .merge(web.public)
            .merge(ai_memory_web::favicon_router())
            .merge(healthz_router());

        // Mutation captured: dropping any host-owned route merge lets the root SPA
        // wildcard return its HTML shell instead of the reserved route response.
        for (method, path) in [
            (axum::http::Method::GET, "/admin/status"),
            (axum::http::Method::POST, "/mcp"),
            (axum::http::Method::POST, "/hook"),
            (axum::http::Method::GET, "/handoff"),
            (axum::http::Method::POST, "/workstream/runs"),
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{path} must reach its authenticated host route"
            );
        }

        // A supervisor probing liveness sends no bearer token, so /healthz has to
        // answer 200 with auth configured — and it is a host-owned route like the
        // ones above, so the SPA wildcard must not serve its shell here either.
        let health = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);

        let api = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(api.status(), StatusCode::UNAUTHORIZED);

        let auth = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(axum::http::Method::POST)
                    .uri("/auth/login")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(auth.status(), StatusCode::NO_CONTENT);

        let favicon = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/favicon.ico")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(favicon.status(), StatusCode::OK);
        assert_eq!(
            favicon.headers().get(header::CONTENT_TYPE),
            Some(&header::HeaderValue::from_static("image/png"))
        );

        let shell = router
            .oneshot(
                Request::builder()
                    .uri("/login")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(shell.status(), StatusCode::OK);
        let body = axum::body::to_bytes(shell.into_body(), 4096).await.unwrap();
        assert!(
            std::str::from_utf8(&body)
                .unwrap()
                .contains("root spa shell"),
            "/login must still use the root SPA fallback"
        );
    }

    #[tokio::test]
    async fn reranker_without_llm_provider_fails_server_setup() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "scratch", None)
            .await
            .unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let server = AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, proj);
        let config = Config {
            reranker: Some("llm".into()),
            ..Config::default()
        };

        let result = configure_consolidator(
            &config,
            server,
            &store,
            &wiki,
            ws,
            proj,
            &ProviderHealth::default(),
        );
        let err = match result {
            Ok(_) => panic!("provider-less reranking must fail server setup"),
            Err(err) => err,
        };
        assert!(
            err.to_string()
                .contains("AI_MEMORY_RERANKER=llm requires AI_MEMORY_LLM_PROVIDER"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn reserve_embedding_keys_with_the_unset_provider_default_stop_startup() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let cfg = Config {
            data_dir: tmp.path().to_path_buf(),
            embedding_fallback_api_key_envs: vec!["GEMINI_KEY_B".into()],
            ..Config::default()
        };
        assert!(cfg.embedder_config().unwrap().unwrap().defaulted);
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();

        let err = match configure_embedder(&cfg, &store, wiki, &ProviderHealth::default()).await {
            Ok(_) => panic!("reserve keys must not be silently dropped by the local default"),
            Err(err) => err,
        };
        assert!(
            err.to_string().contains("embedding_fallback_api_key_envs"),
            "{err:#}"
        );
    }

    #[tokio::test]
    async fn embedder_mismatch_warns_but_keeps_server_startable() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "scratch", None)
            .await
            .unwrap();

        let synthetic: Arc<dyn Embedder> = Arc::new(SyntheticEmbedder::new(64));
        let wiki = Wiki::new(tmp.path(), store.writer.clone())
            .unwrap()
            .with_embedder(synthetic);
        wiki.write_page(WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new("notes/old-embedding.md").unwrap(),
            frontmatter: serde_json::json!({"title": "old embedding"}),
            body: "existing vector row".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: None,
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();

        let cfg = Config {
            data_dir: tmp.path().to_path_buf(),
            embedding_provider: Some("openai".into()),
            runtime_env: crate::config::RuntimeEnv::with_openai_api_key_for_tests("test-key"),
            ..Config::default()
        };
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();

        let provider_health = ProviderHealth::default();
        let (_wiki, embedder) = configure_embedder(&cfg, &store, wiki, &provider_health)
            .await
            .unwrap();

        let embedder = embedder.expect("configured embedder should be enabled");
        assert_eq!(embedder.provider(), "openai");
        assert_eq!(
            provider_health.snapshot().embedding.status,
            ai_memory_llm::ProviderHealthStatus::Unknown
        );
    }

    const RETIRED_GEMINI_EMBEDDING: &str = "models/gemini-embedding-2-preview";

    /// A generated stand-in: no network call is made, but the Google embedder
    /// refuses to build without a key.
    fn fake_gemini_key(index: u8) -> String {
        format!("SYNTHETIC_KEY_{index}")
    }

    /// A page with a body vector stored under the retired Gemini name, the
    /// state an install embedding with `gemini-embedding-2-preview` left.
    async fn store_with_retired_gemini_vector(
        tmp: &TempDir,
    ) -> (
        Store,
        ai_memory_core::WorkspaceId,
        ai_memory_core::ProjectId,
    ) {
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "scratch", None)
            .await
            .unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
        let page = wiki
            .write_page(WritePageRequest {
                workspace_id: ws,
                project_id: proj,
                path: PagePath::new("notes/preview-vector.md").unwrap(),
                frontmatter: serde_json::json!({"title": "preview vector"}),
                body: "embedded under the preview name".into(),
                tier: Tier::Semantic,
                pinned: false,
                title: None,
                admission_ctx: None,
                author_id: None,
                actor: ai_memory_core::ActorContext::anonymous(),
                evidence: Vec::new(),
                trust_class: None,
            })
            .await
            .unwrap();
        store
            .writer
            .store_embedding(
                page,
                vec![0u8; 768 * 4],
                "google".into(),
                RETIRED_GEMINI_EMBEDDING.into(),
                768,
            )
            .await
            .unwrap();
        (store, ws, proj)
    }

    fn gemini_embedding_config(tmp: &TempDir, model: &str) -> Config {
        Config {
            data_dir: tmp.path().to_path_buf(),
            embedding_provider: Some("gemini".into()),
            embedding_model: Some(model.into()),
            runtime_env: crate::config::RuntimeEnv::with_gemini_api_key_for_tests(fake_gemini_key(
                1,
            )),
            ..Config::default()
        }
    }

    /// Google documents `gemini-embedding-2` as the same embedding space as
    /// the retired preview name, so switching the config to it must keep the
    /// stored vectors: the first start relabels them and the backfill finds
    /// nothing to pay for.
    #[tokio::test]
    async fn switching_to_the_renamed_gemini_model_keeps_the_stored_vectors() {
        let tmp = TempDir::new().unwrap();
        let (store, ws, proj) = store_with_retired_gemini_vector(&tmp).await;
        let cfg = gemini_embedding_config(&tmp, "gemini-embedding-2");
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();

        let (wiki, embedder) = configure_embedder(&cfg, &store, wiki, &ProviderHealth::default())
            .await
            .unwrap();
        let embedder = embedder.expect("configured embedder should be enabled");
        assert_eq!(embedder.model_identity(), "models/gemini-embedding-2");

        let mismatch = store
            .reader
            .embedding_meta_for_mismatch(
                embedder.provider().into(),
                embedder.model_identity(),
                embedder.dim(),
            )
            .await
            .unwrap();
        assert!(mismatch.is_empty(), "stale after the rename: {mismatch:?}");
        let counts = run_embedding_backfill(
            &store.reader,
            &store.writer,
            &wiki,
            &embedder,
            ws,
            proj,
            EmbedBackfillOptions {
                dry_run: true,
                ..EmbedBackfillOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(counts.would_embed, 0, "{counts:?}");
    }

    /// Control: an install still configured with the retired name keeps its
    /// labels, since relabeling only ever moves toward the successor.
    #[tokio::test]
    async fn the_retired_gemini_model_keeps_its_vectors_under_its_own_name() {
        let tmp = TempDir::new().unwrap();
        let (store, _ws, _proj) = store_with_retired_gemini_vector(&tmp).await;
        let cfg = gemini_embedding_config(&tmp, "gemini-embedding-2-preview");
        let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();

        let (_wiki, embedder) = configure_embedder(&cfg, &store, wiki, &ProviderHealth::default())
            .await
            .unwrap();
        let embedder = embedder.expect("configured embedder should be enabled");
        assert_eq!(embedder.model_identity(), RETIRED_GEMINI_EMBEDDING);

        let mismatch = store
            .reader
            .embedding_meta_for_mismatch(
                embedder.provider().into(),
                embedder.model_identity(),
                embedder.dim(),
            )
            .await
            .unwrap();
        assert!(mismatch.is_empty(), "{mismatch:?}");
    }

    #[test]
    fn human_auth_intended_from_bootstrap_password_or_recovery() {
        let empty = AuthSettings::default();
        assert!(!human_auth_intended(&empty, false, false));
        assert!(human_auth_intended(&empty, true, false));
        assert!(human_auth_intended(&empty, false, true));
        let recovery = AuthSettings {
            recovery_token: Some(SecretString::from("break-glass-recovery-token-32chr")),
            ..AuthSettings::default()
        };
        assert!(human_auth_intended(&recovery, false, false));
        let initial = AuthSettings {
            initial_root_password: Some(SecretString::from("twelve-chars!!")),
            ..AuthSettings::default()
        };
        assert!(human_auth_intended(&initial, false, false));
    }

    #[test]
    fn human_mode_fails_closed_without_recoverable_root_or_recovery() {
        let err = require_recoverable_root_or_recovery(true, 0, false).unwrap_err();
        assert!(err.to_string().contains("no recoverable root"));
        require_recoverable_root_or_recovery(true, 0, true).unwrap();
        require_recoverable_root_or_recovery(true, 1, false).unwrap();
        require_recoverable_root_or_recovery(false, 0, false).unwrap();
    }

    #[tokio::test]
    async fn maybe_bootstrap_root_is_one_shot() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let first = AuthSettings {
            initial_root_password: Some(SecretString::from("twelve-chars!!")),
            ..AuthSettings::default()
        };
        maybe_bootstrap_root(&store, &first).await.unwrap();
        assert!(store.reader.bootstrap_completed().await.unwrap());
        assert_eq!(store.reader.count_recoverable_roots().await.unwrap(), 1);
        let second = AuthSettings {
            initial_root_password: Some(SecretString::from("different-pass!!")),
            ..AuthSettings::default()
        };
        maybe_bootstrap_root(&store, &second).await.unwrap();
        let login = store
            .reader
            .find_login_user_by_username("root".into())
            .await
            .unwrap()
            .unwrap();
        assert!(
            ai_memory_store::password::verify_password(
                "twelve-chars!!".into(),
                login.password_hash.clone().unwrap(),
            )
            .await
            .unwrap()
        );
        assert!(
            !ai_memory_store::password::verify_password(
                "different-pass!!".into(),
                login.password_hash.unwrap(),
            )
            .await
            .unwrap()
        );
    }

    #[tokio::test]
    async fn maybe_bootstrap_root_fails_closed_on_api_credential_collision() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let mut user = NewUser {
            username: "legacy".into(),
            name: None,
            email: None,
        };
        user.validate().unwrap();
        let user_id = store
            .writer
            .create_human_user(user, ai_memory_core::UserRole::User, None, false)
            .await
            .unwrap();
        let pepper = TokenPepper::new("pepper");
        let password = "twelve-chars!!";
        store
            .writer
            .create_api_credential(
                ApiCredentialId::new(),
                user_id,
                "legacy".into(),
                hash_token(password, &pepper),
                None,
            )
            .await
            .unwrap();
        let auth = AuthSettings {
            token_pepper: Some("pepper".into()),
            initial_root_password: Some(SecretString::from(password)),
            ..AuthSettings::default()
        };
        let err = maybe_bootstrap_root(&store, &auth).await.unwrap_err();
        assert!(
            err.to_string()
                .contains("collides with an existing API credential"),
            "{err}"
        );
        assert!(!store.reader.bootstrap_completed().await.unwrap());

        let state =
            AuthState::new(None).with_multiuser(pepper, store.reader.clone(), store.writer.clone());
        let mut machine_request = Request::builder()
            .header("authorization", format!("Bearer {password}"))
            .body(Body::empty())
            .unwrap();
        assert!(matches!(
            ai_memory_mcp::auth::authenticate_bearer(&state, &mut machine_request)
                .await
                .unwrap(),
            ai_memory_mcp::auth::BearerAuth::Authenticated
        ));
        assert_eq!(
            machine_request
                .extensions()
                .get::<ai_memory_core::AuthLevel>(),
            Some(&ai_memory_core::AuthLevel::User)
        );

        let login = public_auth_router(Arc::new(state))
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "username": "legacy",
                            "password": password,
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::UNAUTHORIZED);
    }

    /// The inputs of [`resolve_oauth_settings`], valid until a case breaks one.
    #[derive(Clone)]
    struct OAuthInputs {
        argv: Vec<&'static str>,
        auth: AuthSettings,
        base_path: &'static str,
        allowed_hosts: Vec<String>,
        auth_enabled: bool,
        sign_in: SignInMethods,
    }

    impl OAuthInputs {
        fn valid() -> Self {
            Self {
                argv: vec![
                    "ai-memory",
                    "serve",
                    "--transport",
                    "http",
                    "--enable-oauth",
                ],
                auth: AuthSettings {
                    token_pepper: Some("pepper".into()),
                    oauth: crate::config::OAuthConfigSettings {
                        issuer: Some("https://memory.example/memory".into()),
                        client_origins: vec!["https://claude.ai".into()],
                    },
                    ..AuthSettings::default()
                },
                base_path: "/memory",
                allowed_hosts: vec!["memory.example".into()],
                auth_enabled: true,
                sign_in: SignInMethods {
                    password: true,
                    api_key: true,
                },
            }
        }

        fn with(mut self, change: impl FnOnce(&mut Self)) -> Self {
            change(&mut self);
            self
        }

        fn issuer(self, issuer: &str) -> Self {
            let issuer = issuer.to_owned();
            self.with(|i| i.auth.oauth.issuer = Some(issuer))
        }

        fn resolve(&self) -> Result<Option<OAuthSettings>> {
            use clap::Parser as _;
            let parsed = crate::cli::Cli::try_parse_from(&self.argv).unwrap();
            let crate::cli::Command::Serve(args) = parsed.command else {
                panic!("serve")
            };
            resolve_oauth_settings(
                &args,
                &self.auth,
                self.base_path,
                &self.allowed_hosts,
                self.auth_enabled,
                self.sign_in,
            )
        }
    }

    /// One case per startup refusal of `serve --enable-oauth` (#2950), each
    /// with its exact message, plus the controls: a valid configuration
    /// resolves, and without the flag nothing in `[auth] oauth.*` is read.
    #[test]
    fn resolve_oauth_settings_refuses_each_misconfiguration() {
        let valid = OAuthInputs::valid;
        let cases: Vec<(&str, OAuthInputs, &str)> = vec![
            (
                "stdio transport",
                valid().with(|i| i.argv = vec!["ai-memory", "serve", "--enable-oauth"]),
                "--enable-oauth requires --transport http",
            ),
            (
                // Without authority `/mcp` admits everyone, so an `amo_` bearer
                // would be pointless and no client would ever see a 401.
                "no root bearer and no human password login",
                valid().with(|i| i.auth_enabled = false),
                "--enable-oauth requires authentication: configure a root bearer token or human password login",
            ),
            (
                "neither sign-in method",
                valid().with(|i| {
                    i.sign_in = SignInMethods {
                        password: false,
                        api_key: false,
                    };
                }),
                "--enable-oauth requires a sign-in method: configure human password login or [auth].token_pepper",
            ),
            (
                "issuer unset",
                valid().with(|i| i.auth.oauth.issuer = None),
                "--enable-oauth requires [auth] oauth.issuer",
            ),
            (
                "issuer blank",
                valid().issuer("  "),
                "--enable-oauth requires [auth] oauth.issuer",
            ),
            (
                "issuer over plain http on a public host",
                valid().issuer("http://memory.example/memory"),
                "invalid [auth] oauth.issuer http://memory.example/memory: `http://memory.example/memory` must use https unless the host is loopback",
            ),
            (
                "issuer with a query",
                valid().issuer("https://memory.example/memory?x=1"),
                "invalid [auth] oauth.issuer https://memory.example/memory?x=1: `https://memory.example/memory?x=1` must not have a query or fragment",
            ),
            (
                "issuer path differs from the base path",
                valid().issuer("https://memory.example/other"),
                "[auth] oauth.issuer path /other must equal the base path /memory",
            ),
            (
                "issuer at the root of a server under a base path",
                valid().issuer("https://memory.example"),
                "[auth] oauth.issuer path / must equal the base path /memory",
            ),
            (
                // Ruling R12: axum panics on a `:` or `*` segment, and the
                // well-known routes are built from the issuer path. Such a
                // base path is not served (normalization drops it), so the
                // equality check refuses the issuer before any router exists.
                "issuer path axum cannot route (`:`)",
                valid()
                    .issuer("https://memory.example/:x")
                    .with(|i| i.base_path = "/:x"),
                "[auth] oauth.issuer path /:x must equal the base path /",
            ),
            (
                "issuer path axum cannot route (`*`)",
                valid()
                    .issuer("https://memory.example/*x")
                    .with(|i| i.base_path = "/*x"),
                "[auth] oauth.issuer path /*x must equal the base path /",
            ),
            (
                "issuer host outside allowed_hosts",
                valid().with(|i| i.allowed_hosts = vec!["other.example".into()]),
                "[auth] oauth.issuer host memory.example is not in allowed_hosts",
            ),
            (
                // The guard compares the Host header a client sends, port
                // included, so the check does too.
                "issuer port outside allowed_hosts",
                valid()
                    .issuer("https://memory.example:8443/memory")
                    .with(|i| i.allowed_hosts = vec!["memory.example:9443".into()]),
                "[auth] oauth.issuer host memory.example:8443 is not in allowed_hosts",
            ),
            (
                "no client origins",
                valid().with(|i| i.auth.oauth.client_origins.clear()),
                "--enable-oauth requires at least one [auth] oauth.client_origins entry",
            ),
            (
                "client origin with a path",
                valid().with(|i| {
                    i.auth
                        .oauth
                        .client_origins
                        .push("https://claude.ai/oauth".into());
                }),
                "invalid [auth] oauth.client_origins entry https://claude.ai/oauth: `https://claude.ai/oauth` must be an origin only (scheme, host and optional port), without a path",
            ),
        ];
        // Every row is checked before failing, so a missing guard shows all
        // the cases it covers.
        let mut wrong = Vec::new();
        for (name, inputs, expected) in cases {
            match inputs.resolve() {
                Err(err) if err.to_string() == expected => {}
                other => wrong.push(format!("{name}: {other:?}")),
            }
        }
        assert!(
            wrong.is_empty(),
            "not refused as expected:\n{}",
            wrong.join("\n")
        );

        // Controls: the valid configuration resolves, as does each variant
        // the guards above must not catch.
        for (name, inputs) in [
            ("valid", valid()),
            (
                "trailing slashes",
                valid()
                    .issuer("https://memory.example/memory/")
                    .with(|i| i.base_path = "/memory/"),
            ),
            (
                "no Host allowlist",
                valid().with(|i| i.allowed_hosts.clear()),
            ),
            (
                "allowlisted without the port",
                valid().issuer("https://memory.example:8443/memory"),
            ),
            (
                "password sign-in only",
                valid().with(|i| i.sign_in.api_key = false),
            ),
            (
                "key sign-in only",
                valid().with(|i| i.sign_in.password = false),
            ),
            (
                "loopback http",
                valid()
                    .issuer("http://127.0.0.1:49374/memory")
                    .with(|i| i.allowed_hosts = vec!["127.0.0.1".into()]),
            ),
        ] {
            let settings = inputs
                .resolve()
                .unwrap_or_else(|e| panic!("{name}: {e}"))
                .unwrap_or_else(|| panic!("{name}: no settings"));
            assert_eq!(settings.issuer.path(), "/memory", "{name}");
            assert_eq!(
                settings
                    .client_origins
                    .iter()
                    .map(ClientOrigin::as_str)
                    .collect::<Vec<_>>(),
                ["https://claude.ai"],
                "{name}"
            );
        }
        // Without the flag the keys are ignored, however broken.
        let off = OAuthInputs {
            argv: vec!["ai-memory", "serve"],
            auth: AuthSettings {
                oauth: crate::config::OAuthConfigSettings {
                    issuer: Some("not a url".into()),
                    client_origins: vec!["ftp://nowhere/x".into()],
                },
                ..AuthSettings::default()
            },
            base_path: "/:x",
            allowed_hosts: Vec::new(),
            auth_enabled: false,
            sign_in: SignInMethods {
                password: false,
                api_key: false,
            },
        };
        assert!(off.resolve().unwrap().is_none());
    }

    /// `serve --enable-oauth` mounts the metadata on the host root and the
    /// page and token endpoint under the base path, all behind the Host guard;
    /// without the flag none of them exists and `/mcp` keeps today's challenge.
    #[tokio::test]
    async fn oauth_routes_mount_only_with_the_flag_and_honor_base_path_and_host_guard() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let hosts = vec!["memory.example".to_string()];
        let state = |issuer: &str| {
            OAuthState::new(
                OAuthSettings {
                    issuer: Issuer::parse(issuer).unwrap(),
                    client_origins: vec![ClientOrigin::parse("https://claude.ai").unwrap()],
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
        };
        let app = |base: &str, oauth: Option<&OAuthState>| {
            let auth = Arc::new(AuthState::new(Some("root-bearer".into())));
            let machine = mount_machine_routes(
                axum::Router::new(),
                axum::Router::new(),
                store.reader.clone(),
                auth,
            );
            mount_host_guarded(machine, base, &hosts, oauth)
        };
        async fn call(app: &axum::Router, method: &str, uri: &str, host: Option<&str>) -> Response {
            let mut request = Request::builder().method(method).uri(uri);
            if let Some(host) = host {
                request = request.header(header::HOST, host);
            }
            app.clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap()
        }
        let host = Some("memory.example");
        let metadata = "/.well-known/oauth-authorization-server/memory";
        let resource = "/.well-known/oauth-protected-resource/memory/mcp";

        let on = app("/memory", Some(&state("https://memory.example/memory")));
        for path in [metadata, resource] {
            assert_eq!(
                call(&on, "GET", path, host).await.status(),
                StatusCode::OK,
                "{path}"
            );
            assert_eq!(
                call(&on, "GET", path, Some("evil.example")).await.status(),
                StatusCode::FORBIDDEN,
                "{path}"
            );
            assert_eq!(
                call(&on, "GET", path, None).await.status(),
                StatusCode::BAD_REQUEST,
                "{path}"
            );
        }
        // The page and the token endpoint answer under the base path only.
        let page = call(&on, "GET", "/memory/oauth/authorize", host).await;
        assert_ne!(page.status(), StatusCode::NOT_FOUND);
        assert!(
            page.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        let token = call(&on, "POST", "/memory/oauth/token", host).await;
        assert_eq!(token.status(), StatusCode::BAD_REQUEST);
        for (method, path) in [
            ("GET", "/memory/oauth/authorize"),
            ("POST", "/memory/oauth/token"),
        ] {
            assert_eq!(
                call(&on, method, path, Some("evil.example")).await.status(),
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
        for (method, path) in [("GET", "/oauth/authorize"), ("POST", "/oauth/token")] {
            assert_eq!(
                call(&on, method, path, host).await.status(),
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }

        // At the root, the documents and everything else share one router.
        let root = app("", Some(&state("https://memory.example")));
        for path in [
            "/.well-known/oauth-authorization-server",
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource",
        ] {
            assert_eq!(
                call(&root, "GET", path, host).await.status(),
                StatusCode::OK,
                "{path}"
            );
        }
        assert_ne!(
            call(&root, "GET", "/oauth/authorize", host).await.status(),
            StatusCode::NOT_FOUND
        );

        let off = app("/memory", None);
        for (method, path) in [
            ("GET", metadata),
            ("GET", resource),
            ("GET", "/.well-known/oauth-protected-resource"),
            ("GET", "/memory/oauth/authorize"),
            ("POST", "/memory/oauth/token"),
        ] {
            assert_eq!(
                call(&off, method, path, host).await.status(),
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
        let mcp = call(&off, "POST", "/memory/mcp", host).await;
        assert_eq!(mcp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            mcp.headers()[header::WWW_AUTHENTICATE],
            "Bearer realm=\"ai-memory\", error=\"invalid_token\""
        );
    }

    /// Ruling R10 (#2950): the whole sign-in flow through the router `serve`
    /// listens with, assembled by `build_http_app` under `--base-path
    /// /memory`. The engine, the page, the token endpoint, the `/mcp` guard and
    /// the mounts are each tested alone; this is where wiring them together
    /// wrong would show.
    #[tokio::test]
    async fn oauth_flow_end_to_end_on_the_assembled_server() {
        use ai_memory_core::{NewUser, UserRole};
        use clap::Parser as _;
        use std::collections::HashMap;

        const HOST: &str = "memory.example";
        const ISSUER: &str = "https://memory.example/memory";
        const ROOT: &str = "root-bearer-for-the-oauth-e2e-test";
        const PROXY: &str = "proxy-bearer-for-the-oauth-e2e-test";
        const PEPPER: &str = "oauth-e2e-pepper";
        const PASSWORD: &str = "password-for-the-oauth-e2e";
        // RFC 7636 appendix B.
        const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"oauth-e2e","version":"1.0"}}}"#;

        fn form(pairs: &[(&str, &str)]) -> String {
            let mut url = reqwest::Url::parse("http://form.invalid/").unwrap();
            url.query_pairs_mut().extend_pairs(pairs);
            url.query().unwrap_or_default().to_owned()
        }
        async fn body_json(response: Response) -> serde_json::Value {
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }

        // The client's metadata document, on a loopback origin (http is
        // allowed there).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let client_id = format!("{origin}/client.json");
        // A client returns only to its own origin (or loopback).
        let redirect = format!("{origin}/cb");
        let document = serde_json::json!({
            "client_id": client_id,
            "client_name": "OAuth E2E",
            "redirect_uris": [redirect],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        })
        .to_string();
        let documents = axum::Router::new().route(
            "/client.json",
            axum::routing::get(move || {
                let document = document.clone();
                async move { ([(header::CONTENT_TYPE, "application/json")], document) }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, documents).await;
        });

        // alice signs in with a password and also holds an `aim_` key.
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let phc = ai_memory_store::password::hash_password(PASSWORD.into())
            .await
            .unwrap();
        let alice = store
            .writer
            .create_human_user(
                NewUser {
                    username: "alice".into(),
                    name: None,
                    email: None,
                },
                UserRole::User,
                Some(phc),
                false,
            )
            .await
            .unwrap();
        let key = ai_memory_store::generate_api_key().unwrap();
        let key_id = ApiCredentialId::new();
        store
            .writer
            .create_api_credential(
                key_id,
                alice,
                "e2e".into(),
                hash_token(&key, &TokenPepper::new(PEPPER)),
                None,
            )
            .await
            .unwrap();

        let config = Config {
            data_dir: tmp.path().to_path_buf(),
            allowed_hosts: vec![HOST.into()],
            auth: AuthSettings {
                bearer_token: Some(ROOT.into()),
                actor_proxy_bearer_token: Some(PROXY.into()),
                token_pepper: Some(PEPPER.into()),
                oauth: crate::config::OAuthConfigSettings {
                    issuer: Some(ISSUER.into()),
                    client_origins: vec![origin.clone()],
                },
                ..AuthSettings::default()
            },
            ..Config::default()
        };
        let parsed = crate::cli::Cli::try_parse_from([
            "ai-memory",
            "serve",
            "--transport",
            "http",
            "--base-path",
            "/memory",
            "--enable-oauth",
        ])
        .unwrap();
        let crate::cli::Command::Serve(args) = parsed.command else {
            panic!("serve")
        };
        // The decisions `run` takes before it assembles the router.
        let human_mode = human_auth_intended(
            &config.auth,
            store.reader.bootstrap_completed().await.unwrap(),
            store.reader.any_password_hash().await.unwrap(),
        );
        assert!(human_mode);
        let oauth = oauth_settings_for(&args, &config, human_mode).unwrap();
        assert!(oauth.is_some());
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "scratch", None)
            .await
            .unwrap();
        let wiki = Wiki::new(tmp.path(), store.writer.clone())
            .unwrap()
            .with_store_reader(store.reader.clone());
        let server = AiMemoryServer::new(store.reader.clone(), store.writer.clone(), ws, proj)
            .with_wiki(wiki.clone());
        let sanitizer = Sanitizer::new(&config.sanitize).unwrap();
        let active_project = ActiveProject::new();
        let cancel = CancellationToken::new();
        let provider_health = ProviderHealth::default();
        let HttpApp {
            router,
            auth_enabled,
        } = build_http_app(HttpSurface {
            config: &config,
            args: &args,
            store: &store,
            wiki: &wiki,
            server: &server,
            cancel: &cancel,
            ws,
            proj,
            sanitizer: &sanitizer,
            active_project: &active_project,
            consolidator: None,
            llm_providers: LlmProviders::default(),
            embedder: None,
            provider_health: &provider_health,
            session_consolidation_notify: None,
            profile_notify: Arc::new(tokio::sync::Notify::new()),
            bind: "127.0.0.1:49374",
            human_mode,
            trusted_proxy_cidrs: &[],
            cors_origins: &[],
            oauth,
        })
        .await
        .unwrap();
        assert!(auth_enabled);

        // `peer` is what `into_make_service_with_connect_info` gives every
        // request: the login limiter keys on it.
        let send_from = |peer: [u8; 4], request: axum::http::request::Builder, body: String| {
            let router = router.clone();
            async move {
                let mut request = request
                    .header(header::HOST, HOST)
                    .body(Body::from(body))
                    .unwrap();
                request
                    .extensions_mut()
                    .insert(axum::extract::ConnectInfo(SocketAddr::from((peer, 40_000))));
                router.oneshot(request).await.unwrap()
            }
        };
        let send = |request: axum::http::request::Builder, body: String| {
            send_from([127, 0, 0, 1], request, body)
        };
        // `actor` is the user a trusted proxy names.
        let mcp_as = |bearer: Option<&str>, actor: Option<&str>| {
            let mut request = Request::builder()
                .method("POST")
                .uri("/memory/mcp")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json, text/event-stream");
            if let Some(bearer) = bearer {
                request = request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
            }
            if let Some(actor) = actor {
                request = request.header("x-memory-actor-user", actor);
            }
            send(request, INITIALIZE.to_owned())
        };
        let mcp = |bearer: Option<&str>| mcp_as(bearer, None);
        let hook = |bearer: &str, actor: Option<&str>| {
            let mut request = Request::builder()
                .method("POST")
                .uri("/memory/hook")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"));
            if let Some(actor) = actor {
                request = request.header("x-memory-actor-user", actor);
            }
            send(request, "{}".to_owned())
        };
        let params = [
            ("response_type", "code"),
            ("client_id", client_id.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("code_challenge", CHALLENGE),
            ("code_challenge_method", "S256"),
            ("state", "e2e-state"),
        ];
        // The page's form POST, from the page's own origin.
        let page_post = |peer: [u8; 4], fields: &[(&str, &str)]| {
            send_from(
                peer,
                Request::builder()
                    .method("POST")
                    .uri("/memory/oauth/authorize")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header(header::ORIGIN, "https://memory.example")
                    .header("sec-fetch-site", "same-origin"),
                form(fields),
            )
        };
        let sign_in = |credentials: &[(&str, &str)]| {
            let mut fields = params.to_vec();
            fields.extend_from_slice(credentials);
            page_post([127, 0, 0, 1], &fields)
        };
        let code_from = |response: Response| {
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            let location = response.headers()[header::LOCATION].to_str().unwrap();
            assert!(location.starts_with(&format!("{redirect}?")), "{location}");
            let query: HashMap<String, String> = reqwest::Url::parse(location)
                .unwrap()
                .query_pairs()
                .into_owned()
                .collect();
            assert_eq!(query["state"], "e2e-state");
            assert_eq!(query["iss"], ISSUER);
            assert!(query["code"].starts_with("amc_"), "{location}");
            query["code"].clone()
        };
        let exchange = |code: String| {
            send(
                Request::builder()
                    .method("POST")
                    .uri("/memory/oauth/token")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded"),
                form(&[
                    ("grant_type", "authorization_code"),
                    ("code", code.as_str()),
                    ("redirect_uri", redirect.as_str()),
                    ("client_id", client_id.as_str()),
                    ("code_verifier", VERIFIER),
                ]),
            )
        };

        // 1. A bare `/mcp` request learns where to sign in, byte for byte.
        let bare = send(Request::builder().uri("/memory/mcp"), String::new()).await;
        assert_eq!(bare.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            bare.headers()[header::WWW_AUTHENTICATE],
            "Bearer realm=\"ai-memory\", resource_metadata=\"https://memory.example/.well-known/oauth-protected-resource/memory/mcp\", scope=\"mcp\""
        );

        // 2. Both metadata documents, where RFC 9728 and RFC 8414 put them.
        for path in [
            "/.well-known/oauth-protected-resource/memory/mcp",
            "/.well-known/oauth-protected-resource",
        ] {
            let response = send(Request::builder().uri(path), String::new()).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let prm = body_json(response).await;
            assert_eq!(
                prm["resource"], "https://memory.example/memory/mcp",
                "{path}"
            );
            assert_eq!(prm["authorization_servers"], serde_json::json!([ISSUER]));
        }
        let response = send(
            Request::builder().uri("/.well-known/oauth-authorization-server/memory"),
            String::new(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let asm = body_json(response).await;
        assert_eq!(asm["issuer"], ISSUER);
        assert_eq!(
            asm["authorization_endpoint"],
            "https://memory.example/memory/oauth/authorize"
        );
        assert_eq!(
            asm["token_endpoint"],
            "https://memory.example/memory/oauth/token"
        );

        // 3. The sign-in page, offering both methods (a pepper is set).
        let page = send(
            Request::builder().uri(format!("/memory/oauth/authorize?{}", form(&params))),
            String::new(),
        )
        .await;
        assert_eq!(page.status(), StatusCode::OK);
        let html = String::from_utf8(
            axum::body::to_bytes(page.into_body(), 1 << 20)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains(r#"name="method" value="password""#), "{html}");
        assert!(html.contains(r#"name="method" value="api_key""#), "{html}");

        // 4. The password form, from the page's own origin, redirects with a code.
        let code = code_from(
            sign_in(&[
                ("method", "password"),
                ("username", "alice"),
                ("password", PASSWORD),
            ])
            .await,
        );

        // 5. The code buys a token pair.
        let response = exchange(code).await;
        assert_eq!(response.status(), StatusCode::OK);
        let tokens = body_json(response).await;
        let access = tokens["access_token"].as_str().unwrap().to_owned();
        assert!(access.starts_with("amo_"), "{tokens}");
        assert!(
            tokens["refresh_token"]
                .as_str()
                .unwrap()
                .starts_with("amr_"),
            "{tokens}"
        );

        // 6. The access token opens `/mcp` and nothing else.
        assert_eq!(mcp(Some(access.as_str())).await.status(), StatusCode::OK);
        assert_eq!(
            hook(access.as_str(), None).await.status(),
            StatusCode::UNAUTHORIZED
        );

        // 7. The engine the page calls in-process has no URL, under the base
        // path or at the root.
        let check = serde_json::Value::Object(
            params
                .iter()
                .map(|(k, v)| ((*k).to_owned(), serde_json::json!(v)))
                .collect(),
        )
        .to_string();
        for path in [
            "/memory/oauth/v1/authorize/check",
            "/memory/oauth/v1/authorize/decision",
            "/oauth/v1/authorize/check",
            "/oauth/v1/authorize/decision",
        ] {
            let response = send(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .header(header::CONTENT_TYPE, "application/json"),
                check.clone(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }

        // 8. The bearers that worked before still work, on `/mcp` and off it:
        // root, an `aim_` key and the trusted proxy naming its user.
        for (name, bearer, actor) in [
            ("root", ROOT, None),
            ("aim_", key.as_str(), None),
            ("proxy", PROXY, Some("alice")),
        ] {
            assert_eq!(
                mcp_as(Some(bearer), actor).await.status(),
                StatusCode::OK,
                "{name} on /mcp"
            );
            // Past the guard, the hook handler itself refuses the empty event.
            assert_eq!(
                hook(bearer, actor).await.status(),
                StatusCode::BAD_REQUEST,
                "{name} on /hook"
            );
        }

        // Cascade: a token from a key sign-in ends with the key, and only it.
        let code = code_from(sign_in(&[("method", "api_key"), ("api_key", key.as_str())]).await);
        let response = exchange(code).await;
        assert_eq!(response.status(), StatusCode::OK);
        let key_access = body_json(response).await["access_token"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            mcp(Some(key_access.as_str())).await.status(),
            StatusCode::OK
        );
        store.writer.revoke_api_credential(key_id).await.unwrap();
        let revoked = mcp(Some(key_access.as_str())).await;
        assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
        assert!(
            revoked.headers()[header::WWW_AUTHENTICATE]
                .to_str()
                .unwrap()
                .ends_with(", error=\"invalid_token\"")
        );
        assert_eq!(
            mcp(Some(key.as_str())).await.status(),
            StatusCode::UNAUTHORIZED
        );
        // Control: the password grant does not depend on the key.
        assert_eq!(mcp(Some(access.as_str())).await.status(), StatusCode::OK);

        // A hostile `state` comes back byte for byte, as the one `state`
        // parameter, and adds no parameter of its own (T8b).
        let hostile = "a\"b&c#d=e\nf&code=forged&iss=https://evil.example";
        let mut fields: Vec<(&str, &str)> = params
            .iter()
            .map(|&(k, v)| (k, if k == "state" { hostile } else { v }))
            .collect();
        fields.extend_from_slice(&[
            ("method", "password"),
            ("username", "alice"),
            ("password", PASSWORD),
        ]);
        let response = page_post([127, 0, 0, 1], &fields).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let location = response.headers()[header::LOCATION].to_str().unwrap();
        let pairs: Vec<(String, String)> = reqwest::Url::parse(location)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        let keys: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["code", "state", "iss"], "{location}");
        assert_eq!(pairs[1].1, hostile);
        assert_eq!(pairs[2].1, ISSUER);

        // One login budget per peer across `/auth/login` and the page (R1,
        // R14): ten bad logins from peer A spend A's window for the page too,
        // and peer B keeps its own.
        let (peer_a, peer_b) = ([198, 51, 100, 7], [192, 0, 2, 44]);
        for attempt in 0..10 {
            let response = send_from(
                peer_a,
                Request::builder()
                    .method("POST")
                    .uri("/memory/auth/login")
                    .header(header::CONTENT_TYPE, "application/json"),
                serde_json::json!({"username": "alice", "password": "wrong-password-123"})
                    .to_string(),
            )
            .await;
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "login attempt {attempt}"
            );
        }
        let mut good = params.to_vec();
        good.extend_from_slice(&[
            ("method", "password"),
            ("username", "alice"),
            ("password", PASSWORD),
        ]);
        let throttled = page_post(peer_a, &good).await;
        assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(throttled.headers().get(header::LOCATION).is_none());
        // Control: another peer signs in with the same credentials.
        code_from(page_post(peer_b, &good).await);
    }

    #[tokio::test]
    async fn internal_session_introspect_is_inside_host_guard_not_require_bearer() {
        let state = std::sync::Arc::new(
            AuthState::new(Some("root-bearer".into()))
                .with_trusted_proxy_bearer("proxy-bearer-token"),
        );
        let router = apply_host_layer(internal_auth_router(state), vec!["memory.example".into()]);
        let body = Body::from(r#"{"session":"","method":"GET"}"#);

        let missing_host = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/internal/auth/session-introspect")
                    .header("authorization", "Bearer proxy-bearer-token")
                    .header("content-type", "application/json")
                    .body(body)
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing_host.status(), StatusCode::BAD_REQUEST);
        let text = String::from_utf8(
            axum::body::to_bytes(missing_host.into_body(), 4096)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(text.contains("missing Host"), "{text}");

        let bad_host = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/internal/auth/session-introspect")
                    .header("Host", "evil.example")
                    .header("authorization", "Bearer proxy-bearer-token")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"session":"","method":"GET"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_host.status(), StatusCode::FORBIDDEN);

        let allowed = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/internal/auth/session-introspect")
                    .header("Host", "memory.example")
                    .header("authorization", "Bearer proxy-bearer-token")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"session":"","method":"GET"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::OK);
        let json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(allowed.into_body(), 4096)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(json["authenticated"], false);
        let body_text = json.to_string();
        assert!(
            !body_text.contains("X-Memory-Actor"),
            "proxy bearer without actor headers must reach introspect, not MissingIdentity: {body_text}"
        );
    }

    #[tokio::test]
    async fn configured_authority_secrets_cannot_match_api_credentials() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let mut user = NewUser {
            username: "legacy".into(),
            name: None,
            email: None,
        };
        user.validate().unwrap();
        let user_id = store
            .writer
            .create_human_user(user, ai_memory_core::UserRole::User, None, false)
            .await
            .unwrap();
        let pepper = TokenPepper::new("pepper");
        let secret = "configured-authority-collision-32chars";
        store
            .writer
            .create_api_credential(
                ApiCredentialId::new(),
                user_id,
                "legacy".into(),
                hash_token(secret, &pepper),
                None,
            )
            .await
            .unwrap();

        let cases = [
            AuthSettings {
                token_pepper: Some("pepper".into()),
                bearer_token: Some(secret.into()),
                ..AuthSettings::default()
            },
            AuthSettings {
                token_pepper: Some("pepper".into()),
                actor_proxy_bearer_token: Some(secret.into()),
                ..AuthSettings::default()
            },
            AuthSettings {
                token_pepper: Some("pepper".into()),
                recovery_token: Some(SecretString::from(secret)),
                ..AuthSettings::default()
            },
        ];
        for auth in cases {
            let err = validate_configured_secret_collisions(&store, &auth, false)
                .await
                .unwrap_err();
            assert!(
                err.to_string()
                    .contains("collides with an existing API credential")
            );
            assert!(!err.to_string().contains(secret));
        }

        let ignored_initial = AuthSettings {
            token_pepper: Some("pepper".into()),
            initial_root_password: Some(SecretString::from(secret)),
            ..AuthSettings::default()
        };
        validate_configured_secret_collisions(&store, &ignored_initial, false)
            .await
            .unwrap();
        assert!(
            validate_configured_secret_collisions(&store, &ignored_initial, true)
                .await
                .is_err()
        );
    }

    // ── Part B: CORS validation tests ──────────────────────────────────────

    #[test]
    fn validate_cors_origins_rejects_wildcard() {
        let err = validate_cors_origins(&["*".to_string()]).unwrap_err();
        assert!(
            err.to_string().contains("wildcard"),
            "error must mention wildcard: {err}"
        );
    }

    #[test]
    fn validate_cors_origins_rejects_missing_scheme() {
        let err = validate_cors_origins(&["app.example.com".to_string()]).unwrap_err();
        assert!(
            err.to_string().contains("missing a scheme"),
            "error must mention missing scheme: {err}"
        );
    }

    #[test]
    fn validate_cors_origins_rejects_trailing_slash() {
        let err = validate_cors_origins(&["https://app.example.com/".to_string()]).unwrap_err();
        assert!(
            err.to_string().contains("trailing slash"),
            "error must mention trailing slash: {err}"
        );
    }

    #[test]
    fn validate_cors_origins_accepts_well_formed() {
        validate_cors_origins(&[
            "https://app.example.com".to_string(),
            "http://localhost:5173".to_string(),
        ])
        .unwrap();
    }

    #[test]
    fn validate_cors_origins_accepts_empty_list() {
        validate_cors_origins(&[]).unwrap();
    }

    #[test]
    fn merge_cors_origins_deduplicates_preserving_order() {
        let merged = merge_cors_origins(
            &[
                "https://a.example.com".to_string(),
                "https://b.example.com".to_string(),
            ],
            &[
                "https://b.example.com".to_string(),
                "https://c.example.com".to_string(),
            ],
        );
        assert_eq!(
            merged,
            vec![
                "https://a.example.com",
                "https://b.example.com",
                "https://c.example.com"
            ]
        );
    }

    #[tokio::test]
    async fn keepalive_listener_enables_socket_keepalive_when_configured() {
        use axum::serve::Listener as _;

        let raw = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut listener = keepalive_listener(raw, 60);
        let addr = listener.local_addr().unwrap();

        let client = tokio::spawn(async move { tokio::net::TcpStream::connect(addr).await });
        let (accepted, _peer) = listener.accept().await;
        let _client = client.await.unwrap().unwrap();

        let sock_ref = socket2::SockRef::from(&accepted);
        assert!(
            sock_ref.keepalive().unwrap(),
            "SO_KEEPALIVE must be enabled when tcp_keepalive_secs > 0"
        );
    }

    #[tokio::test]
    async fn keepalive_listener_disables_socket_keepalive_when_idle_is_zero() {
        use axum::serve::Listener as _;

        let raw = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut listener = keepalive_listener(raw, 0);
        let addr = listener.local_addr().unwrap();

        let client = tokio::spawn(async move { tokio::net::TcpStream::connect(addr).await });
        let (accepted, _peer) = listener.accept().await;
        let _client = client.await.unwrap().unwrap();

        let sock_ref = socket2::SockRef::from(&accepted);
        assert!(
            !sock_ref.keepalive().unwrap(),
            "SO_KEEPALIVE must stay off when tcp_keepalive_secs = 0"
        );
    }

    struct SlowShutdownEmbedder {
        entered: Arc<tokio::sync::Notify>,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Embedder for SlowShutdownEmbedder {
        fn provider(&self) -> &'static str {
            "synthetic"
        }

        fn model(&self) -> &str {
            "slow-shutdown"
        }

        fn dim(&self) -> u32 {
            16
        }

        async fn embed(&self, _text: &str) -> ai_memory_llm::LlmResult<Vec<f32>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_waiters();
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(vec![0.1; 16])
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn serve_shutdown_stops_watcher_and_maintenance_before_closing_store() {
        let (_tmp, store, wiki, ws, first, second) = two_project_wiki().await;
        for (project, name) in [(first, "first"), (second, "second")] {
            write_test_page(
                &wiki,
                ws,
                project,
                &format!("notes/{name}.md"),
                name,
                Tier::Semantic,
            )
            .await;
        }

        let entered = Arc::new(tokio::sync::Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let embedder: Arc<dyn Embedder> = Arc::new(SlowShutdownEmbedder {
            entered: entered.clone(),
            calls: calls.clone(),
        });
        let wiki = wiki.with_embedder(embedder.clone());
        let cancel = CancellationToken::new();

        let watcher = WatcherHandle::start(wiki.clone()).unwrap();
        let maintenance_tasks = start_maintenance_scheduler(
            MaintenanceSettings {
                enabled: true,
                forget_sweep_interval_secs: 1,
                lint_interval_secs: 1,
                lint_llm_interval_secs: 0,
                embedding_backfill_interval_secs: 1,
                reconcile_tombstones_deleted_pages: false,
            },
            AutoImproveSettings::default(),
            store.reader.clone(),
            store.writer.clone(),
            wiki.clone(),
            Some(embedder),
            LlmProviders::default(),
            crate::config::DecaySettings::default(),
            crate::config::SessionsSettings {
                idle_end_after_hours: 1,
            },
            crate::config::DreamSettings::default(),
            ai_memory_consolidate::ActivityClock::default(),
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
            ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
            false,
            false,
            None,
            true,
            cancel.child_token(),
        )
        .await;
        assert!(
            maintenance_tasks.len() >= 4,
            "expected active maintenance jobs"
        );

        let profile_notify = Arc::new(tokio::sync::Notify::new());
        let profile_task = tokio::spawn(run_profile_worker(
            ProfileWorker {
                reader: store.reader.clone(),
                writer: store.writer.clone(),
                wiki: wiki.clone(),
                llm: None,
                settings: ai_memory_core::profile::ProfileSettings::default(),
                trusted_proxy_identity: false,
            },
            profile_notify,
            cancel.child_token(),
        ));
        let consolidator = Arc::new(Consolidator::new(
            store.reader.clone(),
            store.writer.clone(),
            wiki,
            Arc::new(SuccessfulConsolidationLlm),
            ws,
            first,
        ));
        let session_consolidation_task = tokio::spawn(run_session_consolidation_worker(
            store.writer.clone(),
            store.reader.clone(),
            consolidator,
            test_consolidation_cooldown(&store),
            Arc::new(tokio::sync::Notify::new()),
            cancel.child_token(),
            Arc::new(tokio::sync::Notify::new()),
        ));

        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("startup embedding backfill should enter in-flight work before shutdown");

        let closed = stop_background_tasks_and_close_store(
            &cancel,
            Some(watcher),
            maintenance_tasks,
            Some(profile_task),
            Some(session_consolidation_task),
            &store,
        )
        .await;
        assert!(
            closed,
            "close_store must complete cleanly after stopping watcher and maintenance tasks"
        );

        let settled_calls = calls.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            settled_calls,
            "no background maintenance work may continue running after shutdown completes"
        );
    }

    /// These wait out real one-second pauses.
    mod slow_provider_outage {
        use super::*;
        use ai_memory_llm::ProviderOutage;
        use axum::http::StatusCode;
        use std::collections::VecDeque;
        use std::sync::Mutex;

        #[derive(Clone, Copy)]
        enum Step {
            /// Every provider refused the request.
            Refused,
            /// Every provider failed, one of them after taking the request.
            Ambiguous,
            /// The primary answers a plain 429 and the fallback has no backend.
            RateLimited,
            /// The provider broke while it worked on the request.
            BadGateway,
            /// The gateway has no backend.
            NoBackend,
            /// Another caller had already opened every circuit.
            Skipped,
            /// The provider answered, with nothing usable.
            Empty,
            Page,
        }

        /// Follows the script, then keeps repeating its last step.
        struct Scripted {
            steps: Mutex<VecDeque<Step>>,
            /// The answers, in turn, to the requests that carry [`POISON`].
            poison: Vec<Step>,
            /// Whether each request so far carried [`POISON`].
            asked: Mutex<Vec<bool>>,
        }

        impl Scripted {
            fn new(steps: &[Step], poison: &[Step]) -> Self {
                Self {
                    steps: Mutex::new(steps.iter().copied().collect()),
                    poison: poison.to_vec(),
                    asked: Mutex::new(Vec::new()),
                }
            }

            fn asked(&self) -> Vec<bool> {
                self.asked.lock().unwrap().clone()
            }
        }

        const POISON: &str = "brings the model down";

        #[async_trait::async_trait]
        impl LlmProvider for Scripted {
            fn name(&self) -> &'static str {
                "scripted"
            }

            fn model(&self) -> &str {
                "test"
            }

            async fn complete(&self, _request: ChatRequest) -> LlmResult<ChatResponse> {
                panic!("session consolidation uses structured output")
            }

            async fn complete_structured_raw(
                &self,
                request: ChatRequest,
                schema: serde_json::Value,
            ) -> LlmResult<serde_json::Value> {
                let poisoned = request.messages.iter().any(|m| m.content.contains(POISON));
                let before = self
                    .asked()
                    .into_iter()
                    .filter(|poisoned| *poisoned)
                    .count();
                self.asked.lock().unwrap().push(poisoned);
                let step = if poisoned {
                    self.poison[before % self.poison.len()]
                } else {
                    let mut steps = self.steps.lock().unwrap();
                    let step = steps[0];
                    if steps.len() > 1 {
                        steps.pop_front();
                    }
                    step
                };
                let (attempted, refused) = match step {
                    Step::Refused => (2, true),
                    Step::Ambiguous => (2, false),
                    Step::Skipped => (0, true),
                    Step::RateLimited => {
                        // A new chain each time: its circuits are closed.
                        let candidate = |failure| {
                            let calls = Arc::new(AtomicUsize::new(0));
                            let provider = Arc::new(FailingConsolidationLlm { failure, calls });
                            ai_memory_llm::Candidate::new("test", "test", provider)
                        };
                        return ai_memory_llm::FallbackLlmProvider::new(vec![
                            candidate(ConsolidationFailure::RateLimited),
                            candidate(ConsolidationFailure::NoBackend),
                        ])
                        .complete_structured_raw(request, schema)
                        .await;
                    }
                    Step::BadGateway | Step::NoBackend => {
                        let broke = matches!(step, Step::BadGateway);
                        return Err(LlmError::Provider {
                            status: if broke { 502 } else { 503 },
                            body: r#"{"error":{"type":"llm_unavailable"}}"#.into(),
                            retry_after: Some(Duration::ZERO),
                        });
                    }
                    Step::Empty => {
                        return Err(LlmError::EmptyContent {
                            model: "test".into(),
                        });
                    }
                    Step::Page => {
                        return Ok(serde_json::json!({
                            "title": "Session", "body_markdown": "Summary.", "tags": []
                        }));
                    }
                };
                Err(LlmError::AllCandidatesFailed {
                    attempted,
                    summary: String::new(),
                    outage: Some(ProviderOutage {
                        attempted,
                        refused,
                        retry_after: None,
                    }),
                })
            }
        }

        type Rows = Vec<(String, u32)>;

        /// Queue rows as `(state, attempts)`, oldest session first.
        fn queue(db: &Path) -> Rows {
            let db = rusqlite::Connection::open(db).unwrap();
            db.busy_timeout(Duration::from_secs(5)).unwrap();
            db.prepare(
                "SELECT state, attempts FROM session_consolidation_jobs ORDER BY requested_at",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
        }

        async fn wait_for(what: &str, ready: impl Fn() -> bool) {
            tokio::time::timeout(Duration::from_secs(60), async {
                while !ready() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("never happened: {what}"));
        }

        struct Worker<L> {
            _root: TempDir,
            store: Store,
            ids: (WorkspaceId, ProjectId),
            llm: Arc<L>,
            notify: Arc<tokio::sync::Notify>,
            cancel: CancellationToken,
            task: tokio::task::JoinHandle<()>,
        }

        /// The worker over `sessions` queued sessions, with a constant pause.
        async fn start(steps: &[Step], sessions: usize, pause_secs: u64) -> Worker<Scripted> {
            let llm = Scripted::new(steps, &[]);
            start_with(llm, &vec!["finish"; sessions], 0, pause_secs).await
        }

        /// One session per prompt; the first has already spent `attempts`.
        async fn start_with<L: LlmProvider + 'static>(
            llm: L,
            prompts: &[&str],
            attempts: u32,
            pause_secs: u64,
        ) -> Worker<L> {
            let root = TempDir::new().unwrap();
            let store = Store::open(root.path()).unwrap();
            let writer = &store.writer;
            let workspace = writer.get_or_create_workspace("default").await.unwrap();
            let project = writer
                .get_or_create_project(workspace, "test", None)
                .await
                .unwrap();
            for prompt in prompts {
                enqueue_test_prompt(&store, workspace, project, prompt).await;
            }
            rusqlite::Connection::open(store.db_path())
                .unwrap()
                .execute(
                    "UPDATE session_consolidation_jobs SET attempts = ?1 WHERE requested_at = \
                     (SELECT MIN(requested_at) FROM session_consolidation_jobs)",
                    [attempts],
                )
                .unwrap();
            let llm = Arc::new(llm);
            let consolidator = Arc::new(Consolidator::new(
                store.reader.clone(),
                store.writer.clone(),
                Wiki::new(root.path(), store.writer.clone()).unwrap(),
                llm.clone(),
                workspace,
                project,
            ));
            let cooldown = ConsolidationCooldown::open(
                root.path(),
                [0; 32],
                ai_memory_llm::DEFAULT_QUOTA_COOLDOWN,
                &crate::config::ConsolidationSettings {
                    outage_pause_initial_secs: pause_secs,
                    outage_pause_max_secs: pause_secs,
                    ..Default::default()
                },
            );
            let notify = Arc::new(tokio::sync::Notify::new());
            let cancel = CancellationToken::new();
            let task = tokio::spawn(run_session_consolidation_worker(
                store.writer.clone(),
                store.reader.clone(),
                consolidator,
                cooldown,
                notify.clone(),
                cancel.child_token(),
                Arc::new(tokio::sync::Notify::new()),
            ));
            Worker {
                _root: root,
                store,
                ids: (workspace, project),
                llm,
                notify,
                cancel,
                task,
            }
        }

        /// Rows and provider calls once no session is left to consolidate.
        async fn drained(steps: &[Step], sessions: usize, pause_secs: u64) -> (Rows, usize) {
            let worker = start(steps, sessions, pause_secs).await;
            wait_for("the queue drains", || {
                queue(worker.store.db_path())
                    .iter()
                    .all(|(state, _)| state == "completed" || state == "failed")
            })
            .await;
            worker.cancel.cancel();
            worker.task.await.unwrap();
            let rows = queue(worker.store.db_path());
            (rows, worker.llm.asked().len())
        }

        fn rows(expected: &[(&str, u32)]) -> Rows {
            expected
                .iter()
                .map(|(state, attempts)| ((*state).to_owned(), *attempts))
                .collect()
        }

        #[tokio::test]
        async fn an_outage_costs_one_attempt_however_long_it_lasts() {
            let mut steps = vec![Step::RateLimited; 7];
            steps[1] = Step::Refused;
            steps.push(Step::Page);
            assert_eq!(
                drained(&steps, 3, 1).await,
                (
                    rows(&[("completed", 2), ("completed", 1), ("completed", 1)]),
                    10
                )
            );
        }

        /// The provider refuses two sessions every time, and works. The third
        /// one is served, which ends the sequence, so the first pays again.
        #[tokio::test]
        async fn refused_sessions_do_not_hold_back_the_others() {
            let run = async |refusal| {
                let llm = Scripted::new(&[Step::Page], &[refusal]);
                let worker = start_with(llm, &[POISON, POISON, "finish"], 3, 1).await;
                let db = worker.store.db_path().to_owned();
                wait_for("the first session ends and the third is served", || {
                    let rows = queue(&db);
                    rows[0].0 == "failed" && rows[2].0 == "completed"
                })
                .await;
                worker.cancel.cancel();
                worker.task.await.unwrap();
                let seen = queue(&db);
                assert_eq!([&seen[0].1, &seen[2].1], [&5, &1]);
            };
            tokio::join!(run(Step::RateLimited), run(Step::Refused));
        }

        #[tokio::test]
        async fn a_session_that_ends_during_the_pause_goes_before_a_refused_one() {
            let llm = Scripted::new(&[Step::Page], &[Step::RateLimited]);
            let worker = start_with(llm, &[POISON], 0, 2).await;
            wait_for("the second refusal", || worker.llm.asked().len() == 2).await;
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            enqueue_test_session(&worker.store, worker.ids.0, worker.ids.1).await;
            wait_for("a third request", || worker.llm.asked().len() > 2).await;
            assert_eq!(worker.llm.asked()[..3], [true, true, false]);
            worker.cancel.cancel();
            worker.task.await.unwrap();
        }

        #[tokio::test]
        async fn a_claim_that_reached_no_provider_costs_nothing() {
            let started = std::time::Instant::now();
            assert_eq!(
                drained(&[Step::Skipped, Step::Page], 1, 1).await,
                (rows(&[("completed", 1)]), 2)
            );
            // The worker wakes for the deferred session, not at its next poll.
            assert!(started.elapsed() < SESSION_CONSOLIDATION_POLL_INTERVAL);
        }

        /// The request may be what brings a provider down, so it cannot be
        /// repeated without a limit.
        #[tokio::test]
        async fn a_request_that_may_have_been_received_is_always_charged() {
            assert_eq!(
                drained(&[Step::Ambiguous], 1, 1).await,
                (rows(&[("failed", 5)]), 5)
            );
        }

        /// The request breaks the provider, which is out of service for the two
        /// retries. The session ends at the limit, and the other is served.
        #[tokio::test]
        async fn a_request_that_breaks_the_provider_cannot_repeat_forever() {
            let llm = Scripted::new(
                &[Step::Page],
                &[Step::BadGateway, Step::NoBackend, Step::NoBackend],
            );
            let worker = start_with(llm, &[POISON, "finish"], 0, 1).await;
            let db = worker.store.db_path().to_owned();
            let ended = rows(&[("failed", 5), ("completed", 1)]);
            wait_for("the first session ends and the other is served", || {
                // Skip the backoff between two attempts of one session.
                let writer = rusqlite::Connection::open(&db).unwrap();
                writer.busy_timeout(Duration::from_secs(5)).unwrap();
                writer
                    .execute(
                        "UPDATE session_consolidation_jobs SET next_attempt_at = 0 \
                         WHERE state = 'pending'",
                        [],
                    )
                    .unwrap();
                worker.notify.notify_one();
                queue(&db) == ended
            })
            .await;
            worker.cancel.cancel();
            worker.task.await.unwrap();
        }

        /// The second session's outage starts a new sequence, so it is charged.
        #[tokio::test]
        async fn an_answer_ends_the_sequence_of_outages() {
            use Step::{Empty, Page, Refused};
            assert_eq!(
                drained(&[Refused, Empty, Refused, Page], 2, 1).await,
                (rows(&[("failed", 2), ("completed", 2)]), 4)
            );
            assert_eq!(
                drained(&[Refused, Page, Refused, Page], 2, 1).await,
                (rows(&[("completed", 2), ("completed", 2)]), 4)
            );
        }

        #[tokio::test]
        async fn a_pause_of_zero_keeps_the_failure_terminal() {
            assert_eq!(
                drained(&[Step::Refused], 1, 0).await,
                (rows(&[("failed", 1)]), 1)
            );
        }

        #[tokio::test]
        async fn new_work_waits_for_the_pause_and_shutdown_does_not() {
            let worker = start(&[Step::Refused], 1, 600).await;
            let db = worker.store.db_path().to_owned();
            wait_for("the first outage settles", || {
                queue(&db) == rows(&[("pending", 1)])
            })
            .await;
            enqueue_test_session(&worker.store, worker.ids.0, worker.ids.1).await;
            worker.notify.notify_one();
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(queue(&db), rows(&[("pending", 1), ("pending", 0)]));
            assert_eq!(worker.llm.asked().len(), 1);
            // The charged session is due at once: only the pause holds it.
            let due: i64 = rusqlite::Connection::open(&db)
                .unwrap()
                .query_row(
                    "SELECT MAX(next_attempt_at) FROM session_consolidation_jobs",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(due <= jiff::Timestamp::now().as_microsecond());
            worker.cancel.cancel();
            tokio::time::timeout(Duration::from_secs(10), worker.task)
                .await
                .expect("shutdown must not wait for the pause")
                .unwrap();
        }

        /// A provider that has no backend for its first `down` requests.
        async fn provider(down: usize) -> (String, Arc<AtomicUsize>) {
            let calls = Arc::new(AtomicUsize::new(0));
            let seen = calls.clone();
            let app = axum::Router::new().fallback(move || {
                let up = seen.fetch_add(1, Ordering::SeqCst) >= down;
                async move {
                    let page = serde_json::json!({
                        "title": "Session", "body_markdown": "Summary.", "tags": []
                    });
                    let (status, body) = if up {
                        let answer = serde_json::json!({
                            "id": "1", "object": "chat.completion", "created": 0, "model": "test",
                            "choices": [{
                                "index": 0, "finish_reason": "stop",
                                "message": { "role": "assistant", "content": page.to_string() }
                            }],
                            "usage": {
                                "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2
                            }
                        });
                        (StatusCode::OK, answer)
                    } else {
                        let error = serde_json::json!({
                            "error": { "type": "llm_unavailable", "message": "no backend" }
                        });
                        (StatusCode::SERVICE_UNAVAILABLE, error)
                    };
                    (status, [("retry-after", "1")], axum::Json(body))
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            (url, calls)
        }

        /// The real `serve` with a config file: end one session over `/hook` and
        /// return its queue row once `settled` accepts it.
        async fn serve_one_session(
            primary: &str,
            fallback: Option<&str>,
            settled: impl Fn(&(String, u32)) -> bool,
        ) -> (String, u32) {
            let root = TempDir::new().unwrap();
            // Released before `run` binds it; a lost race fails the bind loudly.
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let fallback = fallback.map_or_else(String::new, |url| {
                format!(
                    "[[llm_fallbacks]]\nprovider = \"openai-compat\"\n\
                     model = \"test\"\nbase_url = \"{url}\"\n"
                )
            });
            let file = root.path().join("config.toml");
            std::fs::write(
                &file,
                format!(
                    "bind = \"127.0.0.1:{port}\"\nconsolidate_on_session_end = true\n\
                     backfill_on_start = false\nembedding_provider = \"none\"\n\
                     llm_provider = \"openai-compat\"\nllm_model = \"test\"\n\
                     llm_base_url = \"{primary}\"\n\
                     [maintenance]\nenabled = false\n\
                     [auto_improve.scheduler]\nenabled = false\n\
                     [consolidation]\noutage_pause_initial_secs = 1\n\
                     outage_pause_max_secs = 1\n{fallback}"
                ),
            )
            .unwrap();
            let data = root.path().join("data");
            let mut config = Config::load(Some(&file), Some(data.clone())).unwrap();
            config.home_dir = None;
            let cli = <crate::cli::Cli as clap::Parser>::try_parse_from([
                "ai-memory",
                "serve",
                "--transport",
                "http",
                "--no-watcher",
            ])
            .unwrap();
            let crate::cli::Command::Serve(args) = cli.command else {
                panic!("serve was parsed as another command");
            };
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let origin = format!("http://127.0.0.1:{port}");
            let drive = async {
                while client
                    .get(format!("{origin}/healthz"))
                    .send()
                    .await
                    .is_err()
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                for event in ["user-prompt-submit", "session-end"] {
                    client
                        .post(format!(
                            "{origin}/hook?event={event}&agent=claude-code&workspace=w&project=p"
                        ))
                        .json(&serde_json::json!({
                            "session_id": "5e551011-0000-4000-8000-000000000001",
                            "prompt": "finish the work",
                        }))
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap();
                    // `/hook` acknowledges before it stores: keep the order.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                loop {
                    if let Some(row) = queue(&data.join("db/memory.sqlite")).pop()
                        && settled(&row)
                    {
                        return row;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };
            tokio::select! {
                stopped = run(&config, args) => panic!("serve stopped: {stopped:?}"),
                row = tokio::time::timeout(Duration::from_secs(60), drive) => {
                    row.expect("the queued session never settled")
                }
            }
        }

        #[tokio::test]
        async fn serve_uses_the_fallback_or_pauses_and_recovers_by_itself() {
            let completed = |row: &(String, u32)| row.0 == "completed";

            // Only the primary is out: the fallback answers the same attempt.
            let (down, down_calls) = provider(usize::MAX).await;
            let (up, up_calls) = provider(0).await;
            let row = serve_one_session(&down, Some(&up), completed).await;
            assert_eq!(row, ("completed".to_owned(), 1));
            assert_eq!(down_calls.load(Ordering::SeqCst), 1);
            assert_eq!(up_calls.load(Ordering::SeqCst), 1);

            // Both are out: the session stays queued instead of failing.
            let settled = |row: &(String, u32)| row.0 != "running" && row.1 > 0;
            let row = serve_one_session(&down, Some(&down), settled).await;
            assert_eq!(row, ("pending".to_owned(), 1));

            // Two outages of three requests each, then the provider is back:
            // only the first outage was charged.
            let (recovering, calls) = provider(6).await;
            let row = serve_one_session(&recovering, None, completed).await;
            assert_eq!(row, ("completed".to_owned(), 2));
            assert_eq!(calls.load(Ordering::SeqCst), 7);
        }
    }
}
