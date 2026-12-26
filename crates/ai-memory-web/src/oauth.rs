//! The OAuth sign-in and consent page.
//!
//! The page renders and the engine decides: every check and every decision is
//! an in-process JSON request to the injected engine router, which owns client
//! validation, credential checks, rate limiting and code issuance. This module
//! owns only the HTML, the same-origin check a plain form POST needs, and the
//! response headers.

use std::collections::HashMap;

use axum::{
    Extension, Form, Router,
    body::Body,
    extract::{DefaultBodyLimit, FromRequest, Query},
    http::{HeaderValue, Request, StatusCode, header},
    middleware::Next,
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde_json::{Map, Value, json};

use crate::engine::Client;
use crate::templates::{HiddenField, OAuthAuthorizeView, OAuthErrorView};
use ai_memory_core::i18n::Localizer;
use askama::Template;

/// The authorization request parameters, in the order the form carries them.
const OAUTH_PARAMS: [&str; 8] = [
    "response_type",
    "client_id",
    "redirect_uri",
    "code_challenge",
    "code_challenge_method",
    "state",
    "scope",
    "resource",
];
/// A form is a few short fields; the engine caps its JSON the same way.
const MAX_FORM_BYTES: usize = 64 * 1024;
const CHECK: &str = "/oauth/v1/authorize/check";
const DECISION: &str = "/oauth/v1/authorize/decision";

#[derive(Clone)]
struct Page {
    engine: Router,
    /// Mount prefix, without a trailing slash.
    root: String,
}

/// Build the sign-in page around the authorization engine router.
///
/// The engine is reached only in-process, so its routes are never exposed on
/// the network; the page forwards the browser request's headers and peer
/// address so the engine's per-IP limiter sees the real client.
pub fn router(base_path: &str, engine: Router) -> Router {
    let root = crate::mount::normalize_prefix(base_path);
    crate::localization::apply(
        Router::new()
            .route("/oauth/authorize", get(show).post(decide))
            .route(
                "/oauth/static/tailwind.css",
                get(crate::routes::statics::tailwind_css),
            )
            .route("/oauth/static/logo.png", get(crate::routes::statics::logo))
            .layer(DefaultBodyLimit::max(MAX_FORM_BYTES))
            .with_state(Page { engine, root })
            .layer(axum::middleware::from_fn(secure)),
    )
}

/// Headers for every response: the page carries codes and credentials, so it
/// is never cached or framed. The CSP deliberately has no `form-action`:
/// Chrome applies it to the redirect after the POST, which goes to the
/// client's own host.
async fn secure(request: Request<Body>, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // `same-origin`, never `no-referrer`: the Fetch standard ("append a
    // request `Origin` header") sends `Origin: null` on a form POST whose
    // policy is `no-referrer`, and `engine::same_origin` refuses that, so no
    // browser could sign in. `same-origin` keeps the real `Origin` on the
    // page's own POST and still sends no `Referer` (with the OAuth parameters
    // in it) on the 303 to the client or the cancel link.
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'self'; img-src 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    response
}

/// The OAuth parameters present in `fields`, as the engine's JSON.
fn params_json(fields: &HashMap<String, String>) -> Map<String, Value> {
    OAUTH_PARAMS
        .iter()
        .filter_map(|name| {
            fields
                .get(*name)
                .map(|value| ((*name).to_owned(), json!(value)))
        })
        .collect()
}

fn hidden_fields(fields: &HashMap<String, String>) -> Vec<HiddenField> {
    OAUTH_PARAMS
        .iter()
        .filter_map(|name| {
            fields.get(*name).map(|value| HiddenField {
                name,
                value: value.clone(),
            })
        })
        .collect()
}

fn client_for(page: &Page, request: &Request<Body>) -> Client {
    Client {
        router: page.engine.clone(),
        headers: request.headers().clone(),
        extensions: request.extensions().clone(),
    }
}

fn render(template: impl Template, status: StatusCode) -> Response {
    match template.render() {
        Ok(html) => (status, Html(html)).into_response(),
        Err(error) => {
            tracing::warn!(%error, "oauth page template failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn error_page(page: &Page, i18n: &Localizer, id: &str, status: StatusCode) -> Response {
    render(
        OAuthErrorView {
            i18n: i18n.clone(),
            root: page.root.clone(),
            message: i18n.text(id),
        },
        status,
    )
}

/// 303 to the engine-supplied URL, or an error page if it cannot be a header.
fn see_other(page: &Page, i18n: &Localizer, url: &str) -> Response {
    match HeaderValue::from_str(url) {
        Ok(location) => {
            let mut response = StatusCode::SEE_OTHER.into_response();
            response.headers_mut().insert(header::LOCATION, location);
            response
        }
        Err(_) => error_page(
            page,
            i18n,
            "web-oauth-invalid-request",
            StatusCode::BAD_REQUEST,
        ),
    }
}

fn text(data: &Value, key: &str) -> String {
    data[key].as_str().unwrap_or_default().to_owned()
}

/// What `check` tells the page about the request, ready to render.
struct Checked {
    view: OAuthAuthorizeView,
}

/// Ask the engine to validate the request. `Err` is the finished response: a
/// redirect for a protocol error, an error page otherwise (never a redirect to
/// an untrusted URI).
async fn check(
    page: &Page,
    client: &Client,
    i18n: &Localizer,
    fields: &HashMap<String, String>,
) -> Result<Checked, Response> {
    let reply = client
        .call(
            "POST",
            CHECK,
            Some(Value::Object(params_json(fields))),
            None,
        )
        .await?;
    if reply.status == StatusCode::BAD_REQUEST
        && let Some(url) = reply.data["redirect"].as_str()
    {
        return Err(see_other(page, i18n, url));
    }
    if !reply.status.is_success() {
        let status = if reply.status.is_server_error() {
            StatusCode::BAD_GATEWAY
        } else {
            StatusCode::BAD_REQUEST
        };
        let id = if status == StatusCode::BAD_GATEWAY {
            "web-oauth-temporarily-unavailable"
        } else {
            "web-oauth-invalid-request"
        };
        return Err(error_page(page, i18n, id, status));
    }
    let data = &reply.data;
    Ok(Checked {
        view: OAuthAuthorizeView {
            i18n: i18n.clone(),
            root: page.root.clone(),
            action: format!("{}/oauth/authorize", page.root),
            client_host: text(data, "client_host"),
            client_name: data["client_name"].as_str().map(str::to_owned),
            redirect_host: text(data, "redirect_host"),
            loopback: data["loopback"] == true,
            password: data["methods"]["password"] == true,
            api_key: data["methods"]["api_key"] == true,
            cancel: text(data, "cancel"),
            hidden: hidden_fields(fields),
            username: String::new(),
            error: None,
        },
    })
}

async fn show(
    Extension(i18n): Extension<Localizer>,
    axum::extract::State(page): axum::extract::State<Page>,
    Query(fields): Query<HashMap<String, String>>,
    request: Request<Body>,
) -> Response {
    let client = client_for(&page, &request);
    match check(&page, &client, &i18n, &fields).await {
        Ok(checked) => render(checked.view, StatusCode::OK),
        Err(response) => response,
    }
}

async fn decide(
    Extension(i18n): Extension<Localizer>,
    axum::extract::State(page): axum::extract::State<Page>,
    request: Request<Body>,
) -> Response {
    // A plain form POST has no JSON or preflight barrier: refuse anything that
    // is not provably from this origin before the engine sees it.
    if !crate::engine::same_origin(request.headers()) {
        return error_page(
            &page,
            &i18n,
            "web-oauth-cross-origin-refused",
            StatusCode::FORBIDDEN,
        );
    }
    let client = client_for(&page, &request);
    let Form(fields) = match Form::<HashMap<String, String>>::from_request(request, &()).await {
        Ok(form) => form,
        Err(_) => {
            return error_page(
                &page,
                &i18n,
                "web-oauth-invalid-request",
                StatusCode::BAD_REQUEST,
            );
        }
    };
    let mut body = params_json(&fields);
    for name in ["method", "username", "password", "api_key"] {
        if let Some(value) = fields.get(name) {
            body.insert(name.to_owned(), json!(value));
        }
    }
    let reply = match client
        .call("POST", DECISION, Some(Value::Object(body)), None)
        .await
    {
        Ok(reply) => reply,
        Err(response) => return response,
    };
    if reply.status.is_success() || reply.status == StatusCode::BAD_REQUEST {
        return match reply.data["redirect"].as_str() {
            Some(url) => see_other(&page, &i18n, url),
            None => error_page(
                &page,
                &i18n,
                "web-oauth-invalid-request",
                StatusCode::BAD_REQUEST,
            ),
        };
    }
    let message = match reply.status {
        StatusCode::UNAUTHORIZED => "web-oauth-invalid-credentials",
        StatusCode::TOO_MANY_REQUESTS => "web-oauth-too-many-attempts",
        StatusCode::FORBIDDEN => "web-oauth-change-password-first",
        // The engine failed (a store outage, say), as `check` reports it: the
        // member's request was fine, so it must not read as their mistake.
        status if status.is_server_error() => {
            return error_page(
                &page,
                &i18n,
                "web-oauth-temporarily-unavailable",
                StatusCode::BAD_GATEWAY,
            );
        }
        _ => {
            return error_page(
                &page,
                &i18n,
                "web-oauth-invalid-request",
                StatusCode::BAD_REQUEST,
            );
        }
    };
    // Re-render with the request's context. The password and key are never
    // echoed back; the username is kept so a typo costs one field.
    match check(&page, &client, &i18n, &fields).await {
        Ok(mut checked) => {
            checked.view.username = fields.get("username").cloned().unwrap_or_default();
            checked.view.error = Some(i18n.text(message));
            render(checked.view, reply.status)
        }
        Err(response) => response,
    }
}
