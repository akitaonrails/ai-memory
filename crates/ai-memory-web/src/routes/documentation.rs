//! Authenticated, build-matched help with caller-visible installation states.

use crate::{
    documentation::{self, Document},
    markdown,
    templates::VERSION,
};
use crate::{features::FeatureState, state::WebState};
use ai_memory_core::{AuthLevel, i18n::Language};
use askama::Template;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use serde::Deserialize;
use std::{borrow::Cow, sync::Arc};

#[derive(Default, Deserialize)]
pub(crate) struct DocsQuery {
    #[serde(default)]
    q: String,
    release: Option<String>,
}

#[derive(Template)]
#[template(path = "documentation_index.html")]
struct IndexView {
    pub i18n: ai_memory_core::i18n::Localizer,
    query: String,
    docs: Vec<&'static Document>,
}

struct ReleaseOption {
    id: String,
    label: String,
    selected: bool,
}

#[derive(Template)]
#[template(path = "documentation_page.html")]
struct DocumentView {
    pub i18n: ai_memory_core::i18n::Localizer,
    doc: &'static Document,
    html: String,
    outline: Vec<markdown::OutlineEntry>,
    source: &'static str,
    current_href: String,
    markdown_href: String,
    releases: Vec<ReleaseOption>,
    selected_release: String,
    sidebar: &'static [Document],
    /// Each status card with the guide section it links to, in the reader's language.
    features: Vec<(FeatureState, String)>,
}

fn response(body: impl IntoResponse) -> Response {
    let mut response = body.into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, no-store"),
    );
    response
}

pub(crate) async fn index(
    axum::Extension(i18n): axum::Extension<ai_memory_core::i18n::Localizer>,
    Query(query): Query<DocsQuery>,
) -> Response {
    if query.q.chars().count() > 200 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let docs = documentation::search_in(&query.q, i18n.language());
    match (IndexView {
        i18n: i18n.clone(),
        query: query.q,
        docs,
    })
    .render()
    {
        Ok(html) => response(Html(html)),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn selected<'a>(
    doc: &'a Document,
    requested: Option<&str>,
    language: Language,
) -> Result<(Cow<'a, str>, String, Vec<ReleaseOption>), StatusCode> {
    let releases = if doc.id.starts_with("changelog") {
        documentation::releases(doc.body)
    } else {
        Vec::new()
    };
    if releases.is_empty() {
        return if requested.is_some() {
            Err(StatusCode::BAD_REQUEST)
        } else {
            Ok((doc.body_for(language).into(), String::new(), Vec::new()))
        };
    }
    let id = requested.unwrap_or(releases[0].id);
    let body = if id == "all" {
        Cow::Borrowed(doc.body)
    } else {
        let body = releases
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.body)
            .ok_or(StatusCode::NOT_FOUND)?;
        // The release heading links through a definition in the changelog footer.
        let reference = format!("[{id}]:");
        let matches = |line: &str| line.starts_with(&reference);
        if !body.lines().any(matches)
            && let Some(definition) = doc.body.lines().rev().find(|line| matches(line))
        {
            Cow::Owned(format!("{body}\n\n{definition}\n"))
        } else {
            Cow::Borrowed(body)
        }
    };
    let mut options: Vec<_> = releases
        .iter()
        .map(|r| ReleaseOption {
            id: r.id.into(),
            label: r.heading.trim_start_matches("## ").into(),
            selected: r.id == id,
        })
        .collect();
    options.push(ReleaseOption {
        id: "all".into(),
        label: "All entries in this series".into(),
        selected: id == "all",
    });
    Ok((body, id.into(), options))
}

pub(crate) async fn page(
    axum::Extension(i18n): axum::Extension<ai_memory_core::i18n::Localizer>,
    State(state): State<Arc<WebState>>,
    auth: Option<axum::Extension<AuthLevel>>,
    Path(slug): Path<String>,
    Query(query): Query<DocsQuery>,
) -> Response {
    let raw = slug.ends_with(".md");
    let Some(doc) = documentation::find(slug.strip_suffix(".md").unwrap_or(&slug)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (body, selected_release, releases) =
        match selected(doc, query.release.as_deref(), i18n.language()) {
            Ok(s) => s,
            Err(s) => return s.into_response(),
        };
    if raw {
        return response((
            [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
            body,
        ));
    }
    let suffix = if selected_release.is_empty() {
        String::new()
    } else {
        format!(
            "?release={}",
            crate::templates::encode_segment(&selected_release)
        )
    };
    let current_href = format!("docs/{}{suffix}", doc.id);
    let source = doc.source_for(i18n.language());
    let rendered = markdown::render_reference_document(&body, |url| {
        documentation::link_from(source, &current_href, url)
    });
    let features = match crate::features::states(&state, auth.map(|v| v.0)).await {
        Ok(rows) => rows,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let features = features
        .into_iter()
        .filter(|f| {
            doc.id == "features"
                || (doc.id != "changelog"
                    && !doc.id.starts_with("changelog")
                    && [
                        "install",
                        "usage",
                        "cookbook",
                        "agent-messaging",
                        "architecture",
                    ]
                    .contains(&doc.id)
                    && ["capture", "tokens", "inbox", "external-clients"].contains(&f.id))
        })
        .map(|f| {
            let guide = documentation::localize_guide(f.guide, i18n.language());
            (f, guide)
        })
        .collect();
    let view = DocumentView {
        i18n: i18n.clone(),
        features,
        doc,
        html: rendered.html,
        source,
        outline: rendered.outline,
        markdown_href: format!("docs/{}.md{suffix}", doc.id),
        current_href,
        releases,
        selected_release,
        sidebar: documentation::DOCUMENTS,
    };
    match view.render() {
        Ok(html) => response(Html(html)),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The `/api/v1` error envelope for a status the shared document lookup
/// returns bare, so an API client can always read `error`.
fn api_error(status: StatusCode) -> Response {
    let message = match status {
        StatusCode::BAD_REQUEST => "this document has no releases to select",
        StatusCode::NOT_FOUND => "unknown document release",
        _ => "internal error",
    };
    super::api::json_error(status, message)
}

pub(crate) async fn api_index(Query(query): Query<DocsQuery>) -> Response {
    if query.q.chars().count() > 200 {
        return super::api::json_error(
            StatusCode::BAD_REQUEST,
            "search is limited to 200 characters",
        );
    }
    response(Json(
        serde_json::json!({"version":VERSION,"documents":documentation::search(&query.q)}),
    ))
}

pub(crate) async fn api_page(Path(slug): Path<String>, Query(query): Query<DocsQuery>) -> Response {
    let Some(doc) = documentation::find(&slug) else {
        return super::api::json_error(StatusCode::NOT_FOUND, "unknown document");
    };
    let (body, release, options) = match selected(doc, query.release.as_deref(), Language::English)
    {
        Ok(s) => s,
        Err(s) => return api_error(s),
    };
    response(Json(
        serde_json::json!({"version":VERSION,"document":doc,"markdown":body,"release":release,"releases":options.into_iter().map(|r|r.id).collect::<Vec<_>>()}),
    ))
}

/// Safe facts only; authorization is recalculated on every request.
pub(crate) async fn api_status(
    State(state): State<Arc<WebState>>,
    auth: Option<axum::Extension<AuthLevel>>,
) -> Response {
    match crate::features::states(&state, auth.map(|v| v.0)).await {
        Ok(features) => {
            let mut r =
                Json(serde_json::json!({"version":VERSION,"features":features})).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(_) => api_error(StatusCode::INTERNAL_SERVER_ERROR),
    }
}
