//! Console-specific helpers around the shared in-process [`Client`].
use crate::engine::Client;
use axum::{
    http::{HeaderMap, header},
    response::Response,
};
use serde_json::Value;

impl Client {
    pub(super) async fn get(&self, path: &str) -> Result<Value, Response> {
        let reply = self.call("GET", path, None, None).await?;
        if reply.status.is_success() {
            Ok(reply.data)
        } else {
            Err(super::failure(
                &self
                    .extensions
                    .get::<ai_memory_core::i18n::Localizer>()
                    .cloned()
                    .unwrap_or_default(),
                reply.status,
                super::views::text(&reply.data, "error"),
            ))
        }
    }
}

pub(super) fn csrf_cookie(headers: &HeaderMap) -> String {
    headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .map(str::trim)
        .find_map(|part| part.strip_prefix("ai_memory_csrf="))
        .unwrap_or("")
        .to_string()
}

pub(super) fn copy_cookies(headers: &HeaderMap, response: &mut Response) {
    for cookie in headers.get_all(header::SET_COOKIE) {
        response
            .headers_mut()
            .append(header::SET_COOKIE, cookie.clone());
    }
}
