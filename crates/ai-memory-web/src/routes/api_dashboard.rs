//! `/api/v1` JSON for dashboard data that only the HTML pages showed (#3022).
//!
//! Each route reads the same store call as its `/web` counterpart and applies
//! the same gate: the project through `lookup_project` (no-create,
//! `ProjectAccess::Read`), sessions through `session_summary_scoped` under
//! `session_owner_filter_for`, the workstream overview through
//! `Capability::Admin`, and inbox counts through the caller's readable
//! repositories. Nothing here computes data the dashboard does not already
//! show.

use std::sync::Arc;

use ai_memory_core::{AuthLevel, SessionId, TokenToolRef};
use ai_memory_store::{OperationalWorkstreamSummary, TokenUsageReport};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Serialize;

use super::api::{
    internal_error, json_error, lookup_project, not_found, session_owner_filter_for, with_no_store,
};
use crate::operations::{UsageQuery, usage_call_total, usage_mean, usage_signal};
use crate::state::WebState;

/// Responses per usage page, as the dashboard pages them.
const USAGE_PAGE_SIZE: usize = 50;

/// Workstreams per overview page, as `/web/workstreams` pages them.
const WORKSTREAM_PAGE_SIZE: usize = 100;
const MAX_WORKSTREAM_PAGE: usize = 10_000;

#[derive(Serialize)]
struct ApiUsage {
    workspace: String,
    project: String,
    /// The session the report is limited to, for the session route.
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    /// Every measured response in scope, before the `calls_*` filters.
    call_count: u64,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    /// Responses matching the filters, before paging.
    matching_calls: u64,
    matching_tokens: u64,
    offset: usize,
    page_size: usize,
    calls: Vec<ApiUsageCall>,
}

#[derive(Serialize)]
struct ApiUsageCall {
    call_id: String,
    session_id: String,
    agent: String,
    model: String,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    total: u64,
    observed_at: String,
    response_at: Option<String>,
    turn_id: Option<String>,
    response_id: Option<String>,
    /// `above_3x_average`, `large_context` or `long_output`; `null` when the
    /// response stands out on none of them.
    signal: Option<&'static str>,
    tools: Vec<TokenToolRef>,
}

fn usage_body(
    workspace: String,
    project: String,
    session_id: Option<SessionId>,
    offset: usize,
    report: TokenUsageReport,
) -> ApiUsage {
    let mean = usage_mean(&report);
    let calls = report
        .calls
        .iter()
        .map(|call| ApiUsageCall {
            call_id: call.call_id.clone(),
            session_id: call.session_id.clone(),
            agent: call.agent.clone(),
            model: call.model.clone(),
            input: call.input,
            output: call.output,
            cache_read: call.cache_read,
            cache_write: call.cache_write,
            total: usage_call_total(call),
            observed_at: call.observed_at.clone(),
            response_at: call.response_at.clone(),
            turn_id: call.turn_id.clone(),
            response_id: call.response_id.clone(),
            signal: usage_signal(report.call_count, mean, call).map(|signal| signal.as_str()),
            tools: call.tools.clone(),
        })
        .collect();
    ApiUsage {
        workspace,
        project,
        session_id: session_id.map(|id| id.to_string()),
        call_count: report.call_count,
        input: report.input,
        output: report.output,
        cache_read: report.cache_read,
        cache_write: report.cache_write,
        matching_calls: report.matching_calls,
        matching_tokens: report.matching_tokens,
        offset,
        page_size: USAGE_PAGE_SIZE,
        calls,
    }
}

fn bad_usage_query(_: StatusCode) -> Response {
    json_error(StatusCode::BAD_REQUEST, "invalid calls_* filter")
}

fn parse_session(raw: &str) -> Result<SessionId, Response> {
    raw.parse::<SessionId>().map_err(|_| {
        json_error(
            StatusCode::BAD_REQUEST,
            format!("invalid session id: {raw}"),
        )
    })
}

/// `GET /api/v1/workspaces/{w}/projects/{p}/usage`: the project's token tab.
pub(super) async fn project_usage_handler(
    State(state): State<Arc<WebState>>,
    viewer: Option<Extension<ai_memory_core::AuthorizedViewer>>,
    actor: Option<Extension<ai_memory_core::ActorContext>>,
    auth: Option<Extension<AuthLevel>>,
    Path((workspace, project)): Path<(String, String)>,
    Query(query): Query<UsageQuery>,
) -> Result<Response, Response> {
    let caller = super::caller_from_auth(auth, viewer);
    let (workspace_id, project_id) = lookup_project(&state, &workspace, &project, caller).await?;
    let calls = query.store_query().map_err(bad_usage_query)?;
    let report = state
        .reader
        .token_usage_report_page(
            workspace_id,
            project_id,
            session_owner_filter_for(actor, auth),
            None,
            calls,
        )
        .await
        .map_err(internal_error)?;
    Ok(with_no_store(
        Json(usage_body(
            workspace,
            project,
            None,
            query.calls_offset,
            report,
        ))
        .into_response(),
    ))
}

/// `GET /api/v1/workspaces/{w}/projects/{p}/sessions/{id}/usage`: the session
/// page's usage panel, behind the session-visibility gate.
pub(super) async fn session_usage_handler(
    State(state): State<Arc<WebState>>,
    viewer: Option<Extension<ai_memory_core::AuthorizedViewer>>,
    actor: Option<Extension<ai_memory_core::ActorContext>>,
    auth: Option<Extension<AuthLevel>>,
    Path((workspace, project, raw_session)): Path<(String, String, String)>,
    Query(query): Query<UsageQuery>,
) -> Result<Response, Response> {
    let caller = super::caller_from_auth(auth, viewer);
    let (workspace_id, project_id) = lookup_project(&state, &workspace, &project, caller).await?;
    let session_id = parse_session(&raw_session)?;
    let calls = query.store_query().map_err(bad_usage_query)?;
    let owner = session_owner_filter_for(actor, auth);
    visible_session(&state, workspace_id, project_id, session_id, owner.clone()).await?;
    let report = state
        .reader
        .token_usage_report_page(workspace_id, project_id, owner, Some(session_id), calls)
        .await
        .map_err(internal_error)?;
    Ok(with_no_store(
        Json(usage_body(
            workspace,
            project,
            Some(session_id),
            query.calls_offset,
            report,
        ))
        .into_response(),
    ))
}

/// The session timeline's gate: a session that left nothing in this project,
/// or that the owner filter hides, reads as not found, so a known id cannot
/// probe another project or operator.
async fn visible_session(
    state: &WebState,
    workspace_id: ai_memory_core::WorkspaceId,
    project_id: ai_memory_core::ProjectId,
    session_id: SessionId,
    owner: ai_memory_core::OwnerFilter,
) -> Result<(), Response> {
    state
        .reader
        .session_summary_scoped(workspace_id, project_id, session_id, owner)
        .await
        .map_err(internal_error)?
        .map(|_| ())
        .ok_or_else(|| not_found(format!("session '{session_id}' not found")))
}

#[derive(Serialize)]
struct ApiRetrievals {
    session_id: String,
    total: u64,
    offset: usize,
    limit: usize,
    records: Vec<ApiRetrieval>,
}

#[derive(Serialize)]
struct ApiRetrieval {
    id: String,
    created_at: String,
    /// Scrubbed on capture, still untrusted text.
    query: String,
    scope_kind: String,
    source: String,
    result_limit: Option<u32>,
    min_relevance: Option<f32>,
    filters: Option<String>,
    duration_us: i64,
    result_count: u32,
    notice: Option<String>,
    hits: Vec<ApiRetrievalHit>,
}

#[derive(Serialize)]
struct ApiRetrievalHit {
    position: u32,
    page_path: String,
    page_version: Option<String>,
    relevance: Option<f32>,
    explanation: Option<String>,
}

/// `GET /api/v1/workspaces/{w}/projects/{p}/sessions/{id}/retrievals`: the
/// session's recorded retrievals, newest first.
pub(super) async fn retrievals_handler(
    State(state): State<Arc<WebState>>,
    viewer: Option<Extension<ai_memory_core::AuthorizedViewer>>,
    actor: Option<Extension<ai_memory_core::ActorContext>>,
    auth: Option<Extension<AuthLevel>>,
    Path((workspace, project, raw_session)): Path<(String, String, String)>,
    Query(query): Query<super::retrievals::RetrievalsQuery>,
) -> Result<Response, Response> {
    let caller = super::caller_from_auth(auth, viewer);
    let (workspace_id, project_id) = lookup_project(&state, &workspace, &project, caller).await?;
    let session_id = parse_session(&raw_session)?;
    visible_session(
        &state,
        workspace_id,
        project_id,
        session_id,
        session_owner_filter_for(actor, auth),
    )
    .await?;
    let limit = query
        .limit
        .unwrap_or(super::retrievals::DEFAULT_PAGE_SIZE)
        .clamp(1, super::retrievals::MAX_PAGE_SIZE);
    let offset = query.offset.unwrap_or(0);
    let page = state
        .reader
        .retrieval_history_page(
            workspace_id,
            project_id,
            session_id,
            i64::try_from(offset).unwrap_or(i64::MAX),
            i64::try_from(limit).unwrap_or(i64::MAX),
        )
        .await
        .map_err(internal_error)?;
    let records = page
        .records
        .into_iter()
        .map(|record| ApiRetrieval {
            id: record.id,
            created_at: record.created_at.to_string(),
            query: record.query,
            scope_kind: record.scope_kind,
            source: record.source,
            result_limit: record.result_limit,
            min_relevance: record.min_relevance,
            filters: record.filters,
            duration_us: record.duration_us,
            result_count: record.result_count,
            notice: record.notice,
            hits: record
                .hits
                .into_iter()
                .map(|hit| ApiRetrievalHit {
                    position: hit.position,
                    page_path: hit.page_path,
                    page_version: hit.page_version,
                    relevance: hit.relevance,
                    explanation: hit.explanation,
                })
                .collect(),
        })
        .collect();
    Ok(with_no_store(
        Json(ApiRetrievals {
            session_id: session_id.to_string(),
            total: u64::try_from(page.total).unwrap_or(0),
            offset,
            limit,
            records,
        })
        .into_response(),
    ))
}

#[derive(Serialize)]
struct ApiWorkstreams {
    page: usize,
    has_next: bool,
    workstreams: Vec<ApiWorkstream>,
}

#[derive(Serialize)]
struct ApiWorkstream {
    workstream_id: String,
    workspace: String,
    project: String,
    name: String,
    /// `active`, `interrupted`, `completed` or `empty`.
    status: &'static str,
    latest_run_id: Option<String>,
    latest_agent: Option<&'static str>,
    event_count: u64,
    linked_harnesses: Vec<&'static str>,
    last_active_at: Option<String>,
    latest_started_at: Option<String>,
    latest_ended_at: Option<String>,
}

fn micros_to_rfc3339(value: i64) -> Option<String> {
    jiff::Timestamp::from_microsecond(value)
        .ok()
        .map(|timestamp| timestamp.to_string())
}

fn workstream_entry(summary: OperationalWorkstreamSummary) -> ApiWorkstream {
    ApiWorkstream {
        workstream_id: summary.workstream_id.to_string(),
        workspace: summary.workspace_name,
        project: summary.project_name,
        name: summary.name,
        status: summary.status.as_str(),
        latest_run_id: summary.latest_run_id.map(|id| id.to_string()),
        latest_agent: summary.latest_agent.map(|agent| agent.as_str()),
        event_count: summary.event_count,
        linked_harnesses: summary
            .linked_harnesses
            .into_iter()
            .map(|agent| agent.as_str())
            .collect(),
        last_active_at: micros_to_rfc3339(summary.last_active_at),
        latest_started_at: summary.latest_started_at.and_then(micros_to_rfc3339),
        latest_ended_at: summary.latest_ended_at.and_then(micros_to_rfc3339),
    }
}

#[derive(serde::Deserialize)]
pub(super) struct WorkstreamsQuery {
    #[serde(default)]
    page: Option<usize>,
}

/// `GET /api/v1/workstreams`: the managed-workstream overview, root-only like
/// `/web/workstreams`. It crosses every scope, so the same `Capability::Admin`
/// decision guards it: anonymous on a multi-user server is 401, any other
/// non-root caller 403.
pub(super) async fn workstreams_handler(
    State(state): State<Arc<WebState>>,
    level: Option<Extension<AuthLevel>>,
    Query(query): Query<WorkstreamsQuery>,
) -> Result<Response, Response> {
    let level = level.map_or(AuthLevel::Anonymous, |Extension(level)| level);
    let distinguishes_operators = state
        .reader
        .distinguishes_operators(state.trusted_proxy_identity)
        .await
        .map_err(internal_error)?;
    if let Err(error) = level.authorize(ai_memory_core::Capability::Admin, distinguishes_operators)
    {
        return Err(if error.is_authentication_required() {
            json_error(StatusCode::UNAUTHORIZED, "authentication required")
        } else {
            json_error(StatusCode::FORBIDDEN, "root access required")
        });
    }
    let page = query.page.unwrap_or(1).clamp(1, MAX_WORKSTREAM_PAGE);
    let offset = (page - 1).saturating_mul(WORKSTREAM_PAGE_SIZE);
    let mut rows = state
        .reader
        .operational_workstreams(WORKSTREAM_PAGE_SIZE + 1, offset)
        .await
        .map_err(internal_error)?;
    let has_next = rows.len() > WORKSTREAM_PAGE_SIZE;
    rows.truncate(WORKSTREAM_PAGE_SIZE);
    Ok(with_no_store(
        Json(ApiWorkstreams {
            page,
            has_next,
            workstreams: rows.into_iter().map(workstream_entry).collect(),
        })
        .into_response(),
    ))
}

#[derive(Serialize)]
struct ApiPendingCounts {
    pending: u64,
    project_count: usize,
    projects: Vec<ApiPendingProject>,
}

#[derive(Serialize)]
struct ApiPendingProject {
    workspace: String,
    project: String,
    pending: u64,
}

/// `GET /api/v1/inbox/pending-counts`: pending mail per readable project,
/// every project rather than the navigation badge's top five. Counts and
/// names only, never message text.
pub(super) async fn pending_counts_handler(
    State(state): State<Arc<WebState>>,
    level: Option<Extension<AuthLevel>>,
    viewer: Option<Extension<ai_memory_core::AuthorizedViewer>>,
) -> Result<Response, Response> {
    let caller = super::caller_from_auth(level, viewer);
    let mut counts = state
        .reader
        .pending_inbox_counts(caller)
        .await
        .map_err(internal_error)?;
    super::notifications::sort_counts(&mut counts);
    Ok(with_no_store(
        Json(ApiPendingCounts {
            pending: counts
                .iter()
                .fold(0_u64, |n, count| n.saturating_add(count.pending)),
            project_count: counts.len(),
            projects: counts
                .into_iter()
                .map(|count| ApiPendingProject {
                    workspace: count.workspace_name,
                    project: count.project_name,
                    pending: count.pending,
                })
                .collect(),
        })
        .into_response(),
    ))
}
