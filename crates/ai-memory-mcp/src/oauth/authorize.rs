//! The authorization engine: validates an authorization request and decides it
//! by password or by `aim_` key.
//!
//! The routes are reached only in-process, from the web crate's page (the
//! page owns the same-origin check and the HTML); nothing here renders a page
//! or sets a cookie. Both routes take and return JSON, and a code is issued
//! only after the credential was verified in this request.

use std::net::IpAddr;

use ai_memory_core::{NATIVE_API_KEY_PREFIX, OAUTH_CODE_PREFIX};
use ai_memory_store::{
    NewAuthorizationCode, OAuthSignIn, SignInProof, StoreError, generate_oauth_secret,
    hash_session_secret, hash_token,
};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Caller, ClientError, ClientMetadata, OAuthState, SCOPE, SignInMethods, host_of,
    is_loopback_host, redirect_uri_matches, resource_is_ours, scope_is_supported,
};
use crate::human_auth::{declares_json_body, dummy_login_failure, peer_ip};

/// Same cap as `/auth/login`: a request is a few short fields.
const MAX_BODY_BYTES: usize = 64 * 1024;
/// A PKCE S256 challenge is the unpadded base64url of a SHA-256 digest.
const CHALLENGE_LEN: usize = 43;

/// `POST /oauth/v1/authorize/check` and `/decision`, at absolute paths (the
/// caller nests them), reachable only in-process.
pub fn engine_router(state: OAuthState) -> Router {
    Router::new()
        .route("/oauth/v1/authorize/check", post(check))
        .route("/oauth/v1/authorize/decision", post(decision))
        .with_state(state)
}

/// The authorization request, as the client put it in the URL. Every field
/// defaults so a missing one is a protocol error rather than a parse failure.
#[derive(Deserialize, Default)]
struct AuthorizeParams {
    #[serde(default)]
    response_type: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: String,
    state: Option<String>,
    scope: Option<String>,
    resource: Option<String>,
}

#[derive(Deserialize)]
struct DecisionBody {
    #[serde(flatten)]
    params: AuthorizeParams,
    #[serde(default)]
    method: String,
    username: Option<String>,
    password: Option<String>,
    api_key: Option<String>,
}

/// A JSON reply that browsers and proxies must not keep: bodies carry codes.
fn reply(status: StatusCode, body: Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn error(status: StatusCode, code: &str) -> Response {
    reply(status, json!({ "error": code }))
}

fn invalid_credentials() -> Response {
    error(StatusCode::UNAUTHORIZED, "invalid_credentials")
}

fn too_many_attempts() -> Response {
    error(StatusCode::TOO_MANY_REQUESTS, "too_many_attempts")
}

fn server_error() -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, "server_error")
}

/// `redirect_uri` plus `pairs` as a query, after any query it already has.
fn redirect_with(redirect_uri: &str, pairs: &[(&str, &str)]) -> Option<String> {
    let query = serde_urlencoded::to_string(pairs).ok()?;
    let sep = if redirect_uri.contains('?') { '&' } else { '?' };
    Some(format!("{redirect_uri}{sep}{query}"))
}

/// The redirect carrying `extra` (an error or a code), the echoed `state` and
/// the issuer (RFC 9207). `None` only if the query cannot be encoded.
fn client_redirect(
    state: &OAuthState,
    params: &AuthorizeParams,
    extra: (&str, &str),
) -> Option<String> {
    let mut pairs = vec![extra];
    if let Some(s) = params.state.as_deref() {
        pairs.push(("state", s));
    }
    pairs.push(("iss", state.issuer().as_str()));
    redirect_with(&params.redirect_uri, &pairs)
}

/// An error the client is told about, once its redirect URI is trusted.
fn protocol_error(state: &OAuthState, params: &AuthorizeParams, code: &str) -> Response {
    match client_redirect(state, params, ("error", code)) {
        Some(url) => reply(StatusCode::BAD_REQUEST, json!({ "redirect": url })),
        None => server_error(),
    }
}

/// Reads a JSON body of at most [`MAX_BODY_BYTES`].
async fn read_json<T: serde::de::DeserializeOwned>(body: Body) -> Result<T, Response> {
    let bytes = axum::body::to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid_request"))?;
    serde_json::from_slice(&bytes).map_err(|_| error(StatusCode::BAD_REQUEST, "invalid_request"))
}

fn unsupported_media_type() -> Response {
    error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type")
}

/// Resolves the client, charging a cache miss to the caller's fetch budget.
/// When that budget (or the origin's) is spent, a `client_id` that backs a
/// live grant is fetched anyway: a stranger spending the budget must not lock
/// connected clients out. The store is asked only in that case.
async fn resolve_client(
    state: &OAuthState,
    client_id: &str,
    ip: IpAddr,
) -> Result<ClientMetadata, ClientError> {
    match state.clients().resolve(client_id, Caller::Peer(ip)).await {
        Err(ClientError::Throttled) => {
            let live = state
                .reader()
                .oauth_client_has_live_grant(client_id.to_owned())
                .await
                .inspect_err(|e| tracing::warn!(error = %e, "oauth authorize: live-grant lookup"))
                .unwrap_or(false);
            if live {
                state
                    .clients()
                    .resolve(client_id, Caller::KnownClient)
                    .await
            } else {
                Err(ClientError::Throttled)
            }
        }
        other => other,
    }
}

/// Validates the request: the client and its redirect URI first (their errors
/// must not redirect, the return is not yet trusted), then the protocol
/// parameters (their errors go back to the client).
async fn validate(
    state: &OAuthState,
    params: &AuthorizeParams,
    ip: IpAddr,
) -> Result<ClientMetadata, Response> {
    let client = resolve_client(state, &params.client_id, ip)
        .await
        .map_err(|e| {
            tracing::info!(error = ?e, "oauth authorize: client refused");
            error(StatusCode::BAD_REQUEST, "invalid_client")
        })?;
    if !client
        .redirect_uris
        .iter()
        .any(|registered| redirect_uri_matches(registered, &params.redirect_uri))
    {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_redirect_uri"));
    }
    if params.response_type != "code" {
        return Err(protocol_error(state, params, "unsupported_response_type"));
    }
    let challenge_ok = params.code_challenge.len() == CHALLENGE_LEN
        && params
            .code_challenge
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if params.code_challenge_method != "S256" || !challenge_ok {
        return Err(protocol_error(state, params, "invalid_request"));
    }
    if !scope_is_supported(params.scope.as_deref()) {
        return Err(protocol_error(state, params, "invalid_scope"));
    }
    if !resource_is_ours(state.issuer(), params.resource.as_deref()) {
        return Err(protocol_error(state, params, "invalid_target"));
    }
    Ok(client)
}

async fn check(State(state): State<OAuthState>, req: Request<Body>) -> Response {
    if !declares_json_body(req.headers()) {
        return unsupported_media_type();
    }
    let ip = peer_ip(req.headers(), req.extensions(), state.trusted_proxy_cidrs());
    let params: AuthorizeParams = match read_json(req.into_body()).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let client = match validate(&state, &params, ip).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let redirect_host = host_of(&params.redirect_uri).unwrap_or_default();
    let (Some(client_host), Some(cancel)) = (
        host_of(&client.client_id),
        client_redirect(&state, &params, ("error", "access_denied")),
    ) else {
        return server_error();
    };
    reply(
        StatusCode::OK,
        check_view(
            &client_host,
            &redirect_host,
            state.sign_in(),
            &cancel,
            client.client_name.as_deref(),
        ),
    )
}

/// What the consent page shows for a valid request: who asks, where it
/// returns (and whether that is a loopback address), and how to sign in.
fn check_view(
    client_host: &str,
    redirect_host: &str,
    methods: SignInMethods,
    cancel: &str,
    client_name: Option<&str>,
) -> Value {
    let mut body = json!({
        "client_host": client_host,
        "redirect_host": redirect_host,
        "loopback": is_loopback_host(redirect_host),
        "methods": { "password": methods.password, "api_key": methods.api_key },
        "cancel": cancel,
    });
    if let Some(name) = client_name {
        body["client_name"] = json!(name);
    }
    body
}

/// Who signed in and what proves it, for the code insert to re-check.
struct Verified {
    user_id: ai_memory_core::UserId,
    sign_in: OAuthSignIn,
    proof: SignInProof,
}

async fn decision(State(state): State<OAuthState>, req: Request<Body>) -> Response {
    if !declares_json_body(req.headers()) {
        return unsupported_media_type();
    }
    let ip = peer_ip(req.headers(), req.extensions(), state.trusted_proxy_cidrs());
    // Before any KDF or fetch: a spent window costs the guesser the request.
    if state.limiter().ip_blocked(ip) {
        return too_many_attempts();
    }
    let body: DecisionBody = match read_json(req.into_body()).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let client = match validate(&state, &body.params, ip).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let methods = state.sign_in();
    let verified = match body.method.as_str() {
        "password" if methods.password => password_sign_in(&state, ip, &body).await,
        "api_key" if methods.api_key => key_sign_in(&state, ip, &body).await,
        _ => return error(StatusCode::BAD_REQUEST, "method_unavailable"),
    };
    let verified = match verified {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match issue_code(&state, verified, &body.params, &client).await {
        Ok(resp) | Err(resp) => resp,
    }
}

/// A failed credential: counted against the IP and indistinguishable from any
/// other failure.
fn credential_failure(state: &OAuthState, ip: IpAddr) -> Response {
    state.limiter().record_ip_failure(ip);
    invalid_credentials()
}

/// The shared "no such sign-in" outcome for a user that is missing, disabled
/// or has no password: a dummy KDF run keeps its timing equal to a wrong
/// password, and the response body matches the other failures.
async fn dummy_failure(state: &OAuthState, ip: IpAddr, password: String) -> Response {
    let resp = dummy_login_failure(state.limiter(), ip, password).await;
    match resp.status() {
        StatusCode::UNAUTHORIZED => invalid_credentials(),
        StatusCode::TOO_MANY_REQUESTS => too_many_attempts(),
        _ => server_error(),
    }
}

async fn password_sign_in(
    state: &OAuthState,
    ip: IpAddr,
    body: &DecisionBody,
) -> Result<Verified, Response> {
    let username = body
        .username
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_owned();
    let password = body.password.clone().unwrap_or_default();
    let login = state
        .reader()
        .find_login_user_by_username(username)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "oauth authorize: user lookup failed");
            server_error()
        })?;
    let Some(login) = login else {
        return Err(dummy_failure(state, ip, password).await);
    };
    if login.user.disabled_at.is_some() {
        return Err(dummy_failure(state, ip, password).await);
    }
    let Some(phc) = login.password_hash.clone() else {
        return Err(dummy_failure(state, ip, password).await);
    };
    let ok = match ai_memory_store::password::verify_password(password, phc.clone()).await {
        Ok(v) => v,
        Err(StoreError::InvalidState(msg)) if msg.contains("saturated") => {
            return Err(too_many_attempts());
        }
        Err(e) => {
            tracing::error!(error = %e, "oauth authorize: password verification failed");
            return Err(server_error());
        }
    };
    if !ok {
        return Err(credential_failure(state, ip));
    }
    // Only after the password proved who this is, so the refusal does not
    // confirm an account's state to someone guessing.
    if login.user.must_change_password {
        return Err(error(StatusCode::FORBIDDEN, "password_change_required"));
    }
    Ok(Verified {
        user_id: login.user.id,
        sign_in: OAuthSignIn::Password,
        proof: SignInProof::PasswordHash(phc),
    })
}

async fn key_sign_in(
    state: &OAuthState,
    ip: IpAddr,
    body: &DecisionBody,
) -> Result<Verified, Response> {
    // `api_key` is only offered with a pepper; without one there is nothing
    // to hash against.
    let Some(pepper) = state.pepper() else {
        return Err(error(StatusCode::BAD_REQUEST, "method_unavailable"));
    };
    let key = body.api_key.as_deref().unwrap_or_default().trim();
    // Only native user keys: the root and proxy bearers, `amk_` keys and
    // anything else fail the same way as a wrong key.
    if !key.starts_with(NATIVE_API_KEY_PREFIX) {
        return Err(credential_failure(state, ip));
    }
    let hash = hash_token(key, pepper);
    // The same lookup an `aim_` bearer gets on `/mcp`: revoked and expired
    // keys are refused exactly as there.
    match state.reader().find_active_user_by_token_hash(hash).await {
        Ok(Some(hit)) => Ok(Verified {
            user_id: hit.user.id,
            sign_in: OAuthSignIn::ApiKey(hit.credential_id),
            proof: SignInProof::ApiKeyHash(hash),
        }),
        Ok(None) => Err(credential_failure(state, ip)),
        Err(e) => {
            tracing::error!(error = %e, "oauth authorize: key lookup failed");
            Err(server_error())
        }
    }
}

/// Stores the code and answers with the client redirect that carries it.
///
/// The store re-checks `verified.proof` inside its insert transaction, so a
/// password change or key revocation that committed after the check above
/// leaves no code behind and reads as a failed sign-in.
async fn issue_code(
    state: &OAuthState,
    verified: Verified,
    params: &AuthorizeParams,
    client: &ClientMetadata,
) -> Result<Response, Response> {
    let code = generate_oauth_secret(OAUTH_CODE_PREFIX).map_err(|e| {
        tracing::error!(error = %e, "oauth authorize: code generation failed");
        server_error()
    })?;
    let stored = state
        .writer()
        .insert_oauth_code(
            hash_session_secret(&code),
            NewAuthorizationCode {
                user_id: verified.user_id,
                sign_in: verified.sign_in,
                proof: verified.proof,
                client_id: client.client_id.clone(),
                client_name: client.client_name.clone(),
                redirect_uri: params.redirect_uri.clone(),
                code_challenge: params.code_challenge.clone(),
                resource: state.issuer().resource(),
                scope: SCOPE.to_owned(),
            },
        )
        .await;
    match stored {
        Ok(()) => {}
        Err(StoreError::InvalidState(_)) => return Err(invalid_credentials()),
        Err(e) => {
            tracing::error!(error = %e, "oauth authorize: storing the code failed");
            return Err(server_error());
        }
    }
    let url = client_redirect(state, params, ("code", &code)).ok_or_else(server_error)?;
    Ok(reply(StatusCode::OK, json!({ "redirect": url })))
}

#[cfg(test)]
mod tests {
    use ai_memory_core::{NewUser, UserRole};
    use ai_memory_store::Store;

    use super::*;
    use crate::oauth::{Issuer, OAuthSettings};

    /// The page warns about a loopback return only when there is one: a
    /// hosted client's `https` return is not flagged.
    #[test]
    fn the_check_view_flags_only_loopback_returns() {
        let methods = SignInMethods {
            password: true,
            api_key: false,
        };
        let view = |host: &str| check_view("claude.ai", host, methods, "https://x/cb?e=1", None);
        assert_eq!(view("claude.ai")["loopback"], false);
        assert_eq!(view("127.0.0.1")["loopback"], true);
        assert_eq!(view("localhost")["loopback"], true);
    }

    /// The store refuses a code whose proof went stale between the engine's
    /// check and the insert (here: the password changed), and the engine
    /// reads that as a failed sign-in, not as a success or a server fault.
    /// The race itself cannot be scheduled through HTTP, so the decision
    /// step is driven with the proof the check would have produced.
    #[tokio::test]
    async fn a_credential_changed_between_check_and_insert_is_refused() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let old = ai_memory_store::password::hash_password("old-password-123".into())
            .await
            .unwrap();
        let user_id = store
            .writer
            .create_human_user(
                NewUser {
                    username: "alice".into(),
                    name: None,
                    email: None,
                },
                UserRole::User,
                Some(old.clone()),
                false,
            )
            .await
            .unwrap();
        let state = OAuthState::new(
            OAuthSettings {
                issuer: Issuer::parse("https://m.example").unwrap(),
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
        );
        let params = AuthorizeParams {
            response_type: "code".into(),
            client_id: "https://client.example/c.json".into(),
            redirect_uri: "https://client.example/cb".into(),
            code_challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".into(),
            code_challenge_method: "S256".into(),
            ..AuthorizeParams::default()
        };
        let client = ClientMetadata {
            client_id: params.client_id.clone(),
            client_name: None,
            redirect_uris: vec![params.redirect_uri.clone()],
        };
        let verified = |proof: &str| Verified {
            user_id,
            sign_in: OAuthSignIn::Password,
            proof: SignInProof::PasswordHash(proof.to_owned()),
        };
        // Control: while the proof still matches, a code is issued.
        let ok = issue_code(&state, verified(&old), &params, &client)
            .await
            .expect("code issued");
        assert_eq!(ok.status(), StatusCode::OK);

        // The password changes after the check passed.
        let new = ai_memory_store::password::hash_password("new-password-456".into())
            .await
            .unwrap();
        store
            .writer
            .reset_human_password(user_id, new, false)
            .await
            .unwrap();
        let refused = issue_code(&state, verified(&old), &params, &client)
            .await
            .expect_err("a stale proof must not issue a code");
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    }
}
