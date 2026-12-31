//! HTTP route for listing open sessions, used by `ai-memory finalize-session`
//! and `ai-memory run` on exit for hookless harnesses.
//!
//! One handler serves two mounts. [`router`] publishes `GET /open-sessions`
//! behind the machine bearer middleware for any authenticated operator.
//! `GET /admin/open-sessions` stays in the admin router behind its root gate
//! for older CLIs.
//!
//! Authentication is the mount's job; authorization here enforces both:
//! - capability gating via [`AuthLevel::authorize`] (`all_owners=true` needs
//!   [`Capability::Admin`], refusing database users and non-root trusted-proxy
//!   callers when the deployment distinguishes operators while preserving
//!   single-operator behavior);
//! - per-project read authorization via
//!   [`lookup_existing_scope_guarded_for_caller`], so a non-root caller can
//!   list only projects they may read and never another operator's private
//!   profile;
//! - owner filtering via [`OwnerFilter::for_actor_context`] unless `all_owners`
//!   was authorized above.

use ai_memory_core::{
    ActorContext, AgentKind, AuthLevel, AuthorizedViewer, Capability, OwnerFilter, SessionId,
};
use ai_memory_store::{
    ProjectAccess, ReaderPool, ResolvedScope, ScopeCaller, lookup_existing_scope_guarded_for_caller,
};
use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::admin::{internal_err, scope_err};

type Reply = (StatusCode, Json<Value>);
type Viewer = Option<Extension<AuthorizedViewer>>;
type Actor = Option<Extension<ActorContext>>;

/// Dependencies of the open-sessions handler.
#[derive(Clone)]
pub struct OpenSessionsState {
    /// Read pool for scope, grant, operator-mode, and session lookups.
    pub reader: ReaderPool,
    /// Whether a trusted proxy can assert operator identities.
    pub trusted_proxy_identity: bool,
}

/// Build the `/open-sessions` router. The caller must apply `require_bearer`,
/// just as for MCP, hooks, `/identity`, and `/messages*`.
pub fn router(state: OpenSessionsState) -> Router {
    Router::new()
        .route("/open-sessions", get(list))
        .with_state(state)
}

/// Query string for `GET /open-sessions` and `GET /admin/open-sessions` — open
/// (not yet ended) sessions for one scope + agent, newest first. Backs the
/// thin `ai-memory finalize-session` command, which posts synthetic
/// session-end hooks for whatever this returns. An exact `session_id` plus
/// `include_ended=true` also matches an already-ended session, for the manual
/// re-finalize path (`finalize-session --reopen`).
#[derive(Debug, Deserialize)]
pub(crate) struct OpenSessionsQuery {
    /// Workspace name (required).
    workspace: String,
    /// Project name (required).
    project: String,
    /// Agent kind filter, kebab-case (`codex`, `claude-code`, …).
    agent: String,
    /// When true, return every open session; otherwise just the newest.
    #[serde(default)]
    all: bool,
    /// Include sessions belonging to OTHER operators.
    ///
    /// Off by default because the caller of this endpoint (`finalize-session`)
    /// acts destructively on what it returns: it ends the session, synthesises
    /// a page from its observations and mints a handoff carrying its raw
    /// prompts. Picking "the newest open session in the scope" across everyone
    /// would do all of that to a colleague's live session. Requires
    /// [`Capability::Admin`] when the deployment distinguishes operators.
    /// Sessions with no recorded operator stay visible either way, so a
    /// single-operator server is unaffected.
    #[serde(default)]
    all_owners: bool,
    /// When set, narrow to exactly this session id (still subject to the
    /// owner filter above) instead of newest-first selection — lets a caller
    /// that captured its own session id at spawn time finalize precisely that
    /// session, even when other sessions for the same agent are open
    /// concurrently in the same project (e.g. multiple terminal tabs each
    /// running Kiro CLI against one repo).
    #[serde(default)]
    session_id: Option<SessionId>,
    /// Also match the exact `session_id` when it already ended, instead of
    /// reporting "no open sessions". `finalize-session --reopen` passes this
    /// when re-closing a session that received new observations after its
    /// first end (e.g. an Antigravity conversation continued after a manual
    /// finalize); the server's normal session-end path then re-runs (page
    /// supersession, handoff, consolidation). Requires `session_id`: reopening
    /// is exact-id-only, never a bulk operation.
    #[serde(default)]
    include_ended: bool,
}

/// Wire shape for one open session in the `GET /open-sessions` and
/// `GET /admin/open-sessions` responses.
#[derive(Debug, Serialize)]
struct OpenSessionEntry {
    session_id: String,
    cwd: Option<String>,
}

/// Parse a kebab-case agent wire string into an [`AgentKind`].
fn parse_agent_kind(raw: &str) -> Option<AgentKind> {
    AgentKind::ALL.into_iter().find(|kind| kind.as_str() == raw)
}

/// `GET /open-sessions` and `GET /admin/open-sessions`: open sessions for one
/// scope and agent, newest first.
pub(crate) async fn list(
    State(state): State<OpenSessionsState>,
    viewer: Viewer,
    actor_ext: Actor,
    level_ext: Option<Extension<AuthLevel>>,
    Query(query): Query<OpenSessionsQuery>,
) -> Result<Reply, Reply> {
    let level_opt = level_ext.map(|Extension(level)| level);
    let level = level_opt.unwrap_or(AuthLevel::Anonymous);
    let distinguishes = state
        .reader
        .distinguishes_operators(state.trusted_proxy_identity)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    let capability = if query.all_owners {
        Capability::Admin
    } else {
        Capability::NormalRead
    };
    if let Err(err) = level.authorize(capability, distinguishes) {
        let status = if err.is_authentication_required() {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::FORBIDDEN
        };
        return Err((status, Json(json!({ "error": err.message() }))));
    }

    if query.all && query.session_id.is_some() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "all and session_id cannot be combined" })),
        ));
    }
    if query.include_ended && query.session_id.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "include_ended requires session_id" })),
        ));
    }
    let Some(agent) = parse_agent_kind(&query.agent) else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("unknown agent kind: {}", query.agent) })),
        ));
    };

    let caller = ScopeCaller::from_auth(level_opt, viewer.map(|Extension(v)| v));
    let (ws, proj) = lookup_existing_scope_guarded_for_caller(
        &state.reader,
        &query.workspace,
        &query.project,
        caller,
        ProjectAccess::Read,
    )
    .await
    .map(ResolvedScope::as_tuple)
    .map_err(scope_err)?;

    let owner_filter = if query.all_owners {
        OwnerFilter::Any
    } else {
        OwnerFilter::for_actor_context(
            &actor_ext.map_or_else(ActorContext::anonymous, |Extension(actor)| actor),
        )
    };
    let sessions = if let Some(session_id) = query.session_id {
        state
            .reader
            .open_session_for_scope_agent_by_id(
                ws,
                proj,
                agent,
                owner_filter,
                session_id,
                query.include_ended,
            )
            .await
            .map(|session| session.into_iter().collect())
    } else {
        let limit = if query.all { None } else { Some(1) };
        state
            .reader
            .open_sessions_for_scope_agent(ws, proj, agent, owner_filter, limit)
            .await
    };
    let sessions: Vec<OpenSessionEntry> = sessions
        .map_err(|e| internal_err(e.to_string()))?
        .into_iter()
        .map(|s| OpenSessionEntry {
            session_id: s.session_id.to_string(),
            cwd: s.cwd,
        })
        .collect();
    let payload = serde_json::to_value(&sessions)
        .map(|list| json!({ "sessions": list }))
        .unwrap_or_else(|_| json!({ "sessions": [] }));
    Ok((StatusCode::OK, Json(payload)))
}
