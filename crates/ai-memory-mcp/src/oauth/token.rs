//! `POST /oauth/token`: the `authorization_code` and `refresh_token` grants.
//!
//! The endpoint never fetches the client document. The code (or the refresh
//! token's grant) is bound to `client_id`, the redirect URI and the resource
//! when it is issued, and the store verifies that binding and the PKCE
//! verifier in the same transaction that consumes the code.

use ai_memory_core::{OAUTH_ACCESS_TOKEN_PREFIX, OAUTH_REFRESH_TOKEN_PREFIX};
use ai_memory_store::oauth::ACCESS_TOKEN_TTL_SECS;
use ai_memory_store::{
    CodeBinding, ExchangeOutcome, NewTokenPair, RefreshOutcome, StoreResult, generate_oauth_secret,
    hash_session_secret,
};
use axum::extract::rejection::FormRejection;
use axum::extract::{DefaultBodyLimit, Form, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use super::{OAuthState, resource_is_ours, scope_is_supported};

/// A token request is a handful of short fields; anything larger is abuse.
const MAX_BODY_BYTES: usize = 16 * 1024;

/// `POST /oauth/token`, at an absolute path (the caller nests it).
pub fn token_router(state: OAuthState) -> Router {
    Router::new()
        .route("/oauth/token", post(token))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

#[derive(Deserialize)]
struct TokenRequest {
    grant_type: Option<String>,
    code: Option<String>,
    redirect_uri: Option<String>,
    client_id: Option<String>,
    code_verifier: Option<String>,
    refresh_token: Option<String>,
    resource: Option<String>,
    scope: Option<String>,
}

/// An RFC 6749 section 5.2 error.
struct TokenError {
    status: StatusCode,
    error: &'static str,
    description: &'static str,
}

impl TokenError {
    const fn new(error: &'static str, description: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            error,
            description,
        }
    }

    fn invalid_request(description: &'static str) -> Self {
        Self::new("invalid_request", description)
    }

    fn invalid_grant() -> Self {
        // One message for every cause: telling a prober whether the code was
        // unknown, expired, replayed or bound to another client would help it.
        Self::new("invalid_grant", "the grant is invalid, expired or revoked")
    }

    fn server_error() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            error: "server_error",
            description: "the server could not issue a token",
        }
    }
}

impl IntoResponse for TokenError {
    fn into_response(self) -> Response {
        no_store(
            self.status,
            Json(json!({"error": self.error, "error_description": self.description})),
        )
    }
}

/// RFC 6749 section 5.1: token responses, errors included, must not be cached.
fn no_store(status: StatusCode, body: impl IntoResponse) -> Response {
    let mut resp = (status, body).into_response();
    let headers = resp.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    resp
}

async fn token(
    State(state): State<OAuthState>,
    form: Result<Form<TokenRequest>, FormRejection>,
) -> Response {
    let Ok(Form(req)) = form else {
        return TokenError::invalid_request("the body is not a valid form").into_response();
    };
    match handle(&state, req).await {
        Ok(resp) => resp,
        Err(e) => e.into_response(),
    }
}

async fn handle(state: &OAuthState, req: TokenRequest) -> Result<Response, TokenError> {
    let grant_type = present(&req.grant_type)
        .ok_or_else(|| TokenError::invalid_request("grant_type is required"))?;
    match grant_type {
        "authorization_code" => authorization_code(state, &req).await,
        "refresh_token" => refresh_token(state, &req).await,
        _ => Err(TokenError::new(
            "unsupported_grant_type",
            "only authorization_code and refresh_token are supported",
        )),
    }
}

async fn authorization_code(
    state: &OAuthState,
    req: &TokenRequest,
) -> Result<Response, TokenError> {
    let code = required(&req.code, "code is required")?;
    let redirect_uri = required(&req.redirect_uri, "redirect_uri is required")?;
    let client_id = required(&req.client_id, "client_id is required")?;
    let verifier = required(&req.code_verifier, "code_verifier is required")?;
    let resource = check_resource(state, req)?;
    check_scope(req)?;
    let code_hash = hash_session_secret(code);
    // A code nobody issued is refused from the reader pool: anonymous junk
    // never takes a slot in the single writer's queue.
    if !state
        .reader()
        .oauth_code_exists(code_hash)
        .await
        .map_err(store_failure)?
    {
        return Err(TokenError::invalid_grant());
    }

    let (access, refresh, tokens) = new_token_pair()?;
    let outcome = state
        .writer()
        .exchange_oauth_code(
            code_hash,
            CodeBinding {
                client_id: client_id.to_owned(),
                redirect_uri: redirect_uri.to_owned(),
                resource,
            },
            verifier.to_owned(),
            tokens,
        )
        .await
        .map_err(store_failure)?;
    match outcome {
        ExchangeOutcome::Issued { scope, .. } => Ok(issued(&access, &refresh, &scope)),
        ExchangeOutcome::Rejected | ExchangeOutcome::Replayed => Err(TokenError::invalid_grant()),
    }
}

async fn refresh_token(state: &OAuthState, req: &TokenRequest) -> Result<Response, TokenError> {
    let presented = required(&req.refresh_token, "refresh_token is required")?;
    let client_id = required(&req.client_id, "client_id is required")?;
    let resource = check_resource(state, req)?;
    check_scope(req)?;
    let refresh_hash = hash_session_secret(presented);
    // Same as for a code: an unknown token never reaches the writer.
    if !state
        .reader()
        .oauth_refresh_token_exists(refresh_hash)
        .await
        .map_err(store_failure)?
    {
        return Err(TokenError::invalid_grant());
    }

    let (access, refresh, tokens) = new_token_pair()?;
    let outcome = state
        .writer()
        .refresh_oauth_tokens(refresh_hash, client_id.to_owned(), resource, tokens)
        .await
        .map_err(store_failure)?;
    match outcome {
        RefreshOutcome::Issued { scope, .. } => Ok(issued(&access, &refresh, &scope)),
        RefreshOutcome::Rejected | RefreshOutcome::Reused => Err(TokenError::invalid_grant()),
    }
}

/// The field when it is present and not empty.
fn present(field: &Option<String>) -> Option<&str> {
    field.as_deref().filter(|v| !v.is_empty())
}

fn required<'a>(
    field: &'a Option<String>,
    description: &'static str,
) -> Result<&'a str, TokenError> {
    present(field).ok_or_else(|| TokenError::invalid_request(description))
}

/// RFC 8707: the configured resource, which an absent `resource` means; any
/// other one asks for a token this server does not issue.
fn check_resource(state: &OAuthState, req: &TokenRequest) -> Result<String, TokenError> {
    if resource_is_ours(state.issuer(), req.resource.as_deref()) {
        Ok(state.issuer().resource())
    } else {
        Err(TokenError::new(
            "invalid_target",
            "resource is not this server's MCP endpoint",
        ))
    }
}

fn check_scope(req: &TokenRequest) -> Result<(), TokenError> {
    if scope_is_supported(req.scope.as_deref()) {
        Ok(())
    } else {
        Err(TokenError::new(
            "invalid_scope",
            "only the mcp scope exists",
        ))
    }
}

fn new_token_pair() -> Result<(String, String, NewTokenPair), TokenError> {
    let pair = || -> StoreResult<_> {
        let access = generate_oauth_secret(OAUTH_ACCESS_TOKEN_PREFIX)?;
        let refresh = generate_oauth_secret(OAUTH_REFRESH_TOKEN_PREFIX)?;
        let tokens = NewTokenPair {
            access_hash: hash_session_secret(&access),
            refresh_hash: hash_session_secret(&refresh),
        };
        Ok((access, refresh, tokens))
    };
    pair().map_err(store_failure)
}

fn store_failure(e: ai_memory_store::StoreError) -> TokenError {
    tracing::error!(error = %e, "OAuth token endpoint store failure");
    TokenError::server_error()
}

fn issued(access: &str, refresh: &str, scope: &str) -> Response {
    no_store(
        StatusCode::OK,
        Json(json!({
            "access_token": access,
            "token_type": "Bearer",
            "expires_in": ACCESS_TOKEN_TTL_SECS,
            "refresh_token": refresh,
            "scope": scope,
        })),
    )
}
