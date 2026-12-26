//! RFC 9728 protected resource metadata and RFC 8414 authorization server
//! metadata. Both are static for the lifetime of the process.

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use super::OAuthState;

/// `.well-known` documents, at absolute paths on the host root.
///
/// RFC 8414 and RFC 9728 insert the well-known segment before the issuer's
/// path, so these cannot live under the base-path nest. The resource metadata
/// is also served at the bare well-known path for clients that probe it
/// without knowing the resource.
pub fn well_known_router(state: OAuthState) -> Router {
    let issuer = state.issuer();
    Router::new()
        .route(
            &issuer.protected_resource_metadata_path(),
            get(protected_resource),
        )
        .route(
            "/.well-known/oauth-protected-resource",
            get(protected_resource),
        )
        .route(
            &issuer.authorization_server_metadata_path(),
            get(authorization_server),
        )
        .with_state(state)
}

async fn protected_resource(State(state): State<OAuthState>) -> Json<Value> {
    let issuer = state.issuer();
    Json(json!({
        "resource": issuer.resource(),
        "authorization_servers": [issuer.as_str()],
        "scopes_supported": ["mcp"],
        "bearer_methods_supported": ["header"],
        "resource_name": "ai-memory",
    }))
}

async fn authorization_server(State(state): State<OAuthState>) -> Json<Value> {
    let issuer = state.issuer().as_str();
    // `offline_access` is deliberately absent: the spec says servers SHOULD NOT
    // list it, and refresh tokens are always issued.
    Json(json!({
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
    }))
}
