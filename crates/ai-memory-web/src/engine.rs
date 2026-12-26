//! In-process requests to an injected router. The management console and the
//! OAuth page both talk to their engine this way, so the engine's own
//! middleware, limiters and authorization stay the only deciders.
use axum::{
    Router,
    body::Body,
    http::{Extensions, HeaderMap, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::Value;
use tower::ServiceExt;

// Fifty bounded observations may include sizeable sanitized bodies.
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct Client {
    pub(crate) router: Router,
    pub(crate) headers: HeaderMap,
    pub(crate) extensions: Extensions,
}
pub(crate) struct Reply {
    pub(crate) status: StatusCode,
    // Only the management console copies the engine's cookies; the OAuth page
    // reads status and body alone.
    #[cfg_attr(not(feature = "management-ui"), allow(dead_code))]
    pub(crate) headers: HeaderMap,
    pub(crate) data: Value,
}
impl Client {
    pub(crate) async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        csrf: Option<&str>,
    ) -> Result<Reply, Response> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .body(
                body.map(|b| Body::from(b.to_string()))
                    .unwrap_or_else(Body::empty),
            )
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
        *request.headers_mut() = self.headers.clone();
        // Forward transport identity for the existing login limiter, not axum's
        // routing parameters or a previous handler's authorization extensions.
        if let Some(peer) = self
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        {
            request.extensions_mut().insert(*peer);
        }
        request.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json"),
        );
        request.headers_mut().remove(header::CONTENT_LENGTH);
        if let Some(csrf) = csrf {
            request.headers_mut().insert(
                "x-csrf-token",
                csrf.parse()
                    .map_err(|_| StatusCode::BAD_REQUEST.into_response())?,
            );
        }
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .map_err(|never| match never {})?;
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, MAX_RESPONSE_BYTES)
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY.into_response())?;
        Ok(Reply {
            status: parts.status,
            headers: parts.headers,
            data: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        })
    }
}

/// A plain form POST must come from this origin: `Origin` equals `Host` and the
/// browser did not mark it cross-site. Forms lack the JSON/preflight barrier.
pub(crate) fn same_origin(headers: &axum::http::HeaderMap) -> bool {
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<axum::http::Uri>().ok());
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok());
    let origin_matches = origin.is_some_and(|origin| {
        matches!(origin.scheme_str(), Some("http" | "https"))
            && origin.path() == "/"
            && origin.query().is_none()
            && origin
                .authority()
                .zip(host)
                .is_some_and(|(authority, host)| authority.as_str().eq_ignore_ascii_case(host))
    });
    let fetch_site_matches = headers.get("sec-fetch-site").is_none_or(|site| {
        site.to_str().is_ok_and(|site| {
            site.eq_ignore_ascii_case("same-origin") || site.eq_ignore_ascii_case("none")
        })
    });
    origin_matches && fetch_site_matches
}
