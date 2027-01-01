//! HTTP routes for cross-project agent messaging, used by `ai-memory message`.
//!
//! The same handlers serve two mounts. [`router`] publishes `/messages*` behind
//! the machine bearer middleware, for any authenticated operator.
//! `/admin/messages*` stays in the admin router behind its root gate, for CLIs
//! older than these routes. Authentication is the mount's job; authorization
//! here is per project, matching the `memory_message_*` MCP tools: a database
//! user carries an `AuthorizedViewer`, so a restricted project admits them only
//! with a grant, and root carries none.

use ai_memory_core::{ActorContext, AgentKind, AuthLevel, AuthorizedViewer, MessageId};
use ai_memory_core::{OwnerFilter, ProjectId, Sanitized, SessionId, WorkspaceId};
use ai_memory_store::{
    ProjectAccess, ReaderPool, ResolvedScope, ScopeCaller, StoreError, WriterHandle,
    authorize_scope_for_caller, lookup_existing_scope,
};
use ai_memory_wiki::{AdmissionOp, Wiki};
use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::admin::{internal_err, scope_err, skip_webhooks_for_admin_request};

/// Caps on stored message text. The body crosses a project-isolation boundary
/// and is untrusted on the receiving side.
pub(crate) const MESSAGE_BODY_MAX_CHARS: usize = 8000;
pub(crate) const MESSAGE_SUBJECT_MAX_CHARS: usize = 200;
pub(crate) const MESSAGE_EVIDENCE_MAX_CHARS: usize = 1_000;

/// Clip to at most `max_chars` characters, counting characters rather than
/// bytes so multibyte text is not truncated mid-cap below its intended length
/// (#2283). The byte-safe cut lands on a character boundary and keeps the
/// shared ellipsis notice.
fn cap_message_chars(input: &str, max_chars: usize) -> String {
    let max_bytes = input
        .char_indices()
        .nth(max_chars)
        .map_or(input.len(), |(end, _)| end);
    ai_memory_core::truncate_utf8_bytes(input, max_bytes)
}

type Reply = (StatusCode, Json<Value>);
type Viewer = Option<Extension<AuthorizedViewer>>;
type Actor = Option<Extension<ActorContext>>;

/// Dependencies of the message handlers.
#[derive(Clone)]
pub struct MessageState {
    /// Read pool for scope, grant and mailbox lookups.
    pub reader: ReaderPool,
    /// Writer actor for mailbox changes.
    pub writer: WriterHandle,
    /// Admission and observer webhooks.
    pub wiki: Wiki,
    /// Whether a trusted proxy can assert operator identities.
    pub trusted_proxy_identity: bool,
}

/// Build the `/messages*` router. The caller must apply `require_bearer`, just
/// as for MCP and hooks.
pub fn router(state: MessageState) -> Router {
    Router::new()
        .route("/messages", get(list))
        .route("/messages/send", post(send))
        .route("/messages/pop", post(pop))
        .route("/messages/cancel", post(cancel))
        .with_state(state)
}

fn caller_from_auth(level: Option<AuthLevel>, viewer: Viewer) -> ScopeCaller {
    ScopeCaller::from_auth(level, viewer.map(|Extension(viewer)| viewer))
}

/// Look up an existing scope and check the caller's grant on it, failing fast.
/// This check alone cannot hold for the write that follows, which is a later
/// writer command; that write goes through [`WriterHandle::for_caller`], which
/// re-checks the grant as it runs.
async fn authorized_scope(
    state: &MessageState,
    workspace: &str,
    project: &str,
    caller: ScopeCaller,
    need: ProjectAccess,
) -> Result<(WorkspaceId, ProjectId), Reply> {
    let scope = lookup_existing_scope(&state.reader, workspace, project)
        .await
        .map_err(scope_err)?;
    let writer = (need == ProjectAccess::Write).then_some(&state.writer);
    authorize_scope_for_caller(&state.reader, writer, scope, caller, need)
        .await
        .map(ResolvedScope::as_tuple)
        .map_err(scope_err)
}

async fn owner_stamp(
    state: &MessageState,
    actor: Option<&ActorContext>,
) -> Result<Option<String>, Reply> {
    let distinguishes = state
        .reader
        .distinguishes_operators(state.trusted_proxy_identity)
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    Ok(ai_memory_core::owner_stamp(
        actor.and_then(ActorContext::identity_key).as_ref(),
        distinguishes,
    ))
}

fn parse_message_id(raw: Option<&str>) -> Result<Option<MessageId>, Reply> {
    // An explicitly blank id is a malformed request, not an absent one: keep it
    // so it is rejected as invalid rather than silently treated as "no id"
    // (#2245).
    raw.map(str::trim)
        .map(str::parse::<MessageId>)
        .transpose()
        .map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "message_id must be a full UUID" })),
            )
        })
}

fn admission_refused(operation: &str, error: impl std::fmt::Display) -> Reply {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": format!("message {operation} refused by admission: {error}") })),
    )
}

/// An `InvalidState` is the full-inbox rejection: a caller error, not a fault.
/// A `Forbidden` is a grant revoked mid-request: the refusal, not a fault.
fn store_err(error: StoreError) -> Reply {
    match error {
        StoreError::Forbidden(reason) => (StatusCode::FORBIDDEN, Json(json!({ "error": reason }))),
        StoreError::InvalidState(msg) => (StatusCode::CONFLICT, Json(json!({ "error": msg }))),
        other => internal_err(other.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ListQuery {
    workspace: String,
    project: String,
    #[serde(rename = "box", default = "default_box")]
    mailbox: String,
    #[serde(default = "default_limit")]
    limit: usize,
    /// Return message bodies and evidence; false replaces them with their lengths.
    #[serde(default = "default_include_body")]
    include_body: bool,
    /// Inbox only: list just the mail this claimant could pop (#2856).
    #[serde(default)]
    claimable_only: bool,
    /// The receiving harness, with `claimable_only`, as on `/messages/pop`.
    #[serde(default)]
    agent: Option<String>,
    /// The caller's own session, with `claimable_only`, as on `/messages/pop`.
    #[serde(default)]
    session_id: Option<String>,
    /// The declared environment label, with `claimable_only`, as on
    /// `/messages/pop` (#3008).
    #[serde(default)]
    environment: Option<String>,
}

fn default_box() -> String {
    "inbox".into()
}

const fn default_limit() -> usize {
    50
}

const fn default_include_body() -> bool {
    true
}

/// Serialized list entries, optionally without the body and evidence.
pub(crate) fn listed_messages<T: serde::Serialize>(messages: &[T], include_body: bool) -> Value {
    let mut value = json!(messages);
    if !include_body && let Some(entries) = value.as_array_mut() {
        for obj in entries.iter_mut().filter_map(Value::as_object_mut) {
            for (field, count) in [("body", "body_chars"), ("evidence", "evidence_chars")] {
                if let Some(Value::String(text)) = obj.remove(field) {
                    obj.insert(count.to_owned(), json!(text.chars().count()));
                }
            }
        }
    }
    value
}

/// `GET /messages` and `GET /admin/messages`: pending mail, oldest first.
pub(crate) async fn list(
    State(state): State<MessageState>,
    viewer: Viewer,
    actor: Actor,
    level: Option<Extension<AuthLevel>>,
    Query(query): Query<ListQuery>,
) -> Result<Reply, Reply> {
    let caller = caller_from_auth(level.map(|Extension(level)| level), viewer);
    let (ws, proj) = authorized_scope(
        &state,
        &query.workspace,
        &query.project,
        caller,
        ProjectAccess::Read,
    )
    .await?;
    let mailbox = match query.mailbox.as_str() {
        "inbox" => ai_memory_core::MessageBox::Inbox,
        "outbox" => ai_memory_core::MessageBox::Outbox,
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": format!("box must be \"inbox\" or \"outbox\", got {other:?}")
                })),
            ));
        }
    };
    let limit = query.limit.clamp(1, 200);
    if !query.claimable_only {
        if query.agent.is_some() || query.session_id.is_some() || query.environment.is_some() {
            return Err(bad_request(
                "agent, session_id and environment only apply with claimable_only=true",
            ));
        }
        let messages = state
            .reader
            .list_messages(ws, proj, mailbox, limit)
            .await
            .map_err(|e| internal_err(e.to_string()))?;
        return Ok((
            StatusCode::OK,
            Json(json!({ "messages": listed_messages(&messages, query.include_body) })),
        ));
    }
    if mailbox != ai_memory_core::MessageBox::Inbox {
        return Err(bad_request("claimable_only applies to the inbox only"));
    }
    // The claimant the pop route would use, so the filtered list and the pop
    // read one rule (#2856).
    let actor = actor.map(|Extension(actor)| actor);
    let (claiming_agent, claiming_session) = claimant(
        &state,
        ws,
        proj,
        query.agent.as_deref(),
        query.session_id.as_deref(),
        actor.as_ref(),
    )
    .await?;
    let messages = state
        .reader
        .list_claimable_messages(
            ai_memory_core::MessageClaim {
                workspace_id: ws,
                project_id: proj,
                claiming_agent,
                claiming_session,
                claiming_environment: declared_environment(query.environment.as_deref())?,
                claiming_user: None,
            },
            limit,
            None,
        )
        .await
        .map_err(|e| internal_err(e.to_string()))?;
    Ok((
        StatusCode::OK,
        Json(json!({
            "messages": listed_messages(&messages, query.include_body),
            "claimable_only": true
        })),
    ))
}

fn bad_request(error: &str) -> Reply {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": error })))
}

/// A declared environment label (#3008): blank means none, anything else
/// must match the [`ai_memory_core::EnvironmentLabel`] grammar.
fn declared_environment(
    raw: Option<&str>,
) -> Result<Option<ai_memory_core::EnvironmentLabel>, Reply> {
    raw.map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map(|raw| ai_memory_core::EnvironmentLabel::parse(raw).map_err(|e| bad_request(&e)))
        .transpose()
}

/// The `to_environment` a sender addresses (#3008). An explicit blank is
/// refused, not read as shared delivery the way a receiver's blank
/// declaration is (#3045); omitted or `null` is shared.
fn addressed_environment(
    raw: Option<&str>,
) -> Result<Option<ai_memory_core::EnvironmentLabel>, Reply> {
    raw.map(|raw| ai_memory_core::EnvironmentLabel::parse(raw).map_err(|e| bad_request(&e)))
        .transpose()
}

/// The harness and session a message route claims as: the declared session's
/// harness, else a declared `agent`, else the actor's, else `other`, the order
/// `memory_message_pop` uses; the session must be visible to the caller in
/// `(ws, proj)`. Shared by
/// `/messages/pop` and the `claimable_only` listing.
async fn claimant(
    state: &MessageState,
    ws: WorkspaceId,
    proj: ProjectId,
    agent: Option<&str>,
    session_id: Option<&str>,
    actor: Option<&ActorContext>,
) -> Result<(AgentKind, Option<SessionId>), Reply> {
    let declared_agent = agent
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map(|raw| {
            let agent = AgentKind::from_wire(raw);
            if agent == AgentKind::Other && raw != "other" {
                Err(bad_request("unknown receiving agent"))
            } else {
                Ok(agent)
            }
        })
        .transpose()?;
    let session = visible_session(state, ws, proj, session_id, actor, "session_id").await?;
    let claiming_agent = session
        .map(|(_, agent)| agent)
        .or(declared_agent)
        .or_else(|| {
            actor
                .and_then(|actor| actor.agent.as_deref())
                .map(AgentKind::from_wire)
        })
        .unwrap_or(AgentKind::Other);
    Ok((claiming_agent, session.map(|(session, _)| session)))
}

#[derive(Debug, Deserialize)]
pub(crate) struct SendBody {
    from_workspace: String,
    from_project: String,
    to_workspace: String,
    to_project: String,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    nature: ai_memory_core::MessageNature,
    #[serde(default)]
    evidence: Option<String>,
    /// What the sender expects of the recipient (#2986); absent leaves the
    /// message unclassified.
    #[serde(default)]
    intent: Option<ai_memory_core::MessageIntent>,
    /// The one session that may claim the message (#2745). It must be a
    /// session the caller can see in the recipient project.
    #[serde(default)]
    to_session: Option<String>,
    /// The environment label that alone may claim the message (#3008).
    #[serde(default)]
    to_environment: Option<String>,
    /// Optional expiry (#2857): RFC 3339 or `YYYY-MM-DD`, in the future.
    #[serde(default)]
    expires_at: Option<String>,
    /// Every session of the recipient project may claim it once (#2855).
    /// Cannot be combined with `to_session`.
    #[serde(default)]
    broadcast: bool,
    body: String,
}

/// The session a message route names, when it names one: it must be visible in
/// `(ws, proj)` under the caller's owner filter. An unknown session and one the
/// caller may not see get the same refusal, so the field cannot probe for
/// session ids.
async fn visible_session(
    state: &MessageState,
    ws: WorkspaceId,
    proj: ProjectId,
    raw: Option<&str>,
    actor: Option<&ActorContext>,
    field: &str,
) -> Result<Option<(SessionId, AgentKind)>, Reply> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    let session = SessionId::from_native(raw);
    let owner = actor.map_or(OwnerFilter::Unattributed, OwnerFilter::for_actor_context);
    match state
        .reader
        .session_summary_scoped(ws, proj, session, owner)
        .await
        .map_err(|e| internal_err(e.to_string()))?
    {
        Some(summary) => Ok(Some((session, AgentKind::from_wire(&summary.agent_kind)))),
        None => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("{field} is not a registered session you can see in this project")
            })),
        )),
    }
}

/// `POST /messages/send` and `POST /admin/messages/send`.
///
/// Both scopes use the no-create lookup, so a typo'd project fails closed. The
/// recipient needs write access: delivery puts text into its agents' context,
/// and the mailbox must not be a way around a restricted project's grants.
/// Text is secret-scrubbed with the hook ingress sanitizer before it is capped.
pub(crate) async fn send(
    State(state): State<MessageState>,
    viewer: Viewer,
    actor: Actor,
    level: Option<Extension<AuthLevel>>,
    headers: HeaderMap,
    Json(req): Json<SendBody>,
) -> Result<Reply, Reply> {
    let caller = caller_from_auth(level.as_ref().map(|Extension(level)| *level), viewer);
    let (from_ws, from_proj) = authorized_scope(
        &state,
        &req.from_workspace,
        &req.from_project,
        caller,
        ProjectAccess::Read,
    )
    .await?;
    let (to_ws, to_proj) = authorized_scope(
        &state,
        &req.to_workspace,
        &req.to_project,
        caller,
        ProjectAccess::Write,
    )
    .await?;

    let sanitizer = state.wiki.sanitizer();
    let mut truncated_fields = serde_json::Map::new();
    let mut cap = |field: &str, raw: &str, limit| {
        let scrubbed = sanitizer.scrub(raw);
        let stored = cap_message_chars(&scrubbed, limit);
        if stored.len() < scrubbed.len() {
            // The ellipsis takes three bytes. Count the actual stored
            // characters, which can be fewer than the nominal cap.
            truncated_fields.insert(
                field.to_owned(),
                json!({
                    "original_chars": scrubbed.chars().count(),
                    "stored_chars": stored.chars().count(),
                }),
            );
        }
        stored
    };
    let body = cap("body", &req.body, MESSAGE_BODY_MAX_CHARS);
    let subject = req
        .subject
        .as_deref()
        .map(|s| cap("subject", s, MESSAGE_SUBJECT_MAX_CHARS))
        .filter(|s| !s.is_empty());
    let evidence = req
        .evidence
        .as_deref()
        .map(|s| cap("evidence", s, MESSAGE_EVIDENCE_MAX_CHARS))
        .filter(|s| !s.trim().is_empty());
    if req.nature == ai_memory_core::MessageNature::Measured && evidence.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "evidence_required: measured messages require non-empty evidence"
            })),
        ));
    }

    let expires_at = req
        .expires_at
        .as_deref()
        .map(|raw| ai_memory_core::parse_message_expires_at(raw, jiff::Timestamp::now()))
        .transpose()
        .map_err(|reason| (StatusCode::BAD_REQUEST, Json(json!({ "error": reason }))))?
        .flatten();
    if req.broadcast
        && req
            .to_session
            .as_deref()
            .is_some_and(|raw| !raw.trim().is_empty())
    {
        return Err(bad_request(
            "broadcast mail goes to every session; drop to_session or broadcast",
        ));
    }

    let to_environment = addressed_environment(req.to_environment.as_deref())?;
    // `visible_session` reads a receiver's blank `session_id` as none. A
    // sender's blank address is refused, not queued as shared mail (#3108).
    if req
        .to_session
        .as_deref()
        .is_some_and(|raw| raw.trim().is_empty())
    {
        return Err(bad_request(
            "to_session is blank: name one session, or omit it for shared mail",
        ));
    }
    let actor = actor.map(|Extension(actor)| actor);
    let to_session = visible_session(
        &state,
        to_ws,
        to_proj,
        req.to_session.as_deref(),
        actor.as_ref(),
        "to_session",
    )
    .await?
    .map(|(session, _)| session);
    let from_owner_user = owner_stamp(&state, actor.as_ref()).await?;
    let message = ai_memory_core::NewAgentMessage {
        from_workspace_id: from_ws,
        from_project_id: from_proj,
        from_agent: AgentKind::Other,
        from_session_id: None,
        from_owner_user,
        to_workspace_id: to_ws,
        to_project_id: to_proj,
        to_agent: None,
        to_session,
        to_environment: to_environment.clone(),
        subject,
        body,
        nature: req.nature,
        evidence,
        intent: req.intent,
        expires_at,
        broadcast: req.broadcast,
    };

    // Admission is asked at the crossing point, the recipient scope.
    let admission = state
        .wiki
        .authorize_operation(
            to_ws,
            to_proj,
            AdmissionOp::MessageSend,
            actor.unwrap_or_else(ActorContext::anonymous),
            skip_webhooks_for_admin_request(level, &headers),
        )
        .await
        .map_err(|e| admission_refused("send", e))?;
    let (queued_to_agent, queued_to_session) = (message.to_agent, message.to_session);
    let id = state
        .writer
        .for_caller(
            caller,
            &[
                (from_ws, from_proj, ProjectAccess::Read),
                (to_ws, to_proj, ProjectAccess::Write),
            ],
        )
        .insert_message(Sanitized::new(message, sanitizer))
        .await
        .map_err(store_err)?;
    if let Some(mut ctx) = admission {
        state
            .wiki
            .describe_queued_message(
                &mut ctx,
                id,
                queued_to_agent,
                queued_to_session,
                from_ws,
                from_proj,
            )
            .await;
        state.wiki.notify_operation_observers(&ctx);
    }
    // Echo only requested delivery options. Older servers accept unknown
    // fields but queue ordinary mail with no expiry.
    let mut reply = json!({ "message_id": id.to_string() });
    if let Some(session) = to_session {
        reply["to_session"] = json!(session.to_string());
    }
    if let Some(at) = expires_at {
        reply["expires_at"] = json!(at.to_string());
    }
    if req.broadcast {
        reply["broadcast"] = json!(true);
    }
    if let Some(label) = to_environment {
        reply["to_environment"] = json!(label.as_str());
    }
    if !truncated_fields.is_empty() {
        reply["truncated"] = json!(true);
        reply["truncated_fields"] = Value::Object(truncated_fields);
    }
    Ok((StatusCode::OK, Json(reply)))
}

#[derive(Debug, Deserialize)]
pub(crate) struct PopBody {
    #[serde(default)]
    agent: Option<String>,
    workspace: String,
    project: String,
    #[serde(default)]
    message_id: Option<String>,
    /// The caller's own session, to receive mail addressed to it (#2745).
    #[serde(default)]
    session_id: Option<String>,
    /// The environment label the caller declares, to receive mail addressed
    /// to it (#3008). Routing only: it grants nothing.
    #[serde(default)]
    environment: Option<String>,
}

/// `POST /messages/pop` and `POST /admin/messages/pop`: claim one inbox message
/// exactly once. Returns `{"message": null}` when nothing matched.
pub(crate) async fn pop(
    State(state): State<MessageState>,
    viewer: Viewer,
    actor: Actor,
    level: Option<Extension<AuthLevel>>,
    headers: HeaderMap,
    Json(req): Json<PopBody>,
) -> Result<Reply, Reply> {
    let caller = caller_from_auth(level.as_ref().map(|Extension(level)| *level), viewer);
    let (ws, proj) = authorized_scope(
        &state,
        &req.workspace,
        &req.project,
        caller,
        ProjectAccess::Write,
    )
    .await?;
    let specific_id = parse_message_id(req.message_id.as_deref())?;
    let claiming_environment = declared_environment(req.environment.as_deref())?;
    let actor = actor.map(|Extension(actor)| actor);
    let (claiming_agent, claiming_session) = claimant(
        &state,
        ws,
        proj,
        req.agent.as_deref(),
        req.session_id.as_deref(),
        actor.as_ref(),
    )
    .await?;
    let claiming_user = owner_stamp(&state, actor.as_ref()).await?;
    let admission = state
        .wiki
        .authorize_operation(
            ws,
            proj,
            AdmissionOp::MessagePop,
            actor.unwrap_or_else(ActorContext::anonymous),
            skip_webhooks_for_admin_request(level, &headers),
        )
        .await
        .map_err(|e| admission_refused("pop", e))?;

    let claim = ai_memory_core::MessageClaim {
        workspace_id: ws,
        project_id: proj,
        claiming_agent,
        claiming_session,
        claiming_environment,
        claiming_user,
    };
    let writer = state
        .writer
        .for_caller(caller, &[(ws, proj, ProjectAccess::Write)]);
    match writer.pop_message(claim, specific_id).await {
        Ok(Some(message)) => {
            if let Some(ctx) = admission.as_ref() {
                state.wiki.notify_operation_observers(ctx);
            }
            Ok((
                StatusCode::OK,
                Json(json!({
                    "message": message,
                    "security_notice": ai_memory_core::UNTRUSTED_MESSAGE_NOTICE,
                })),
            ))
        }
        Ok(None) => Ok((StatusCode::OK, Json(json!({ "message": null })))),
        // `message_expired` (#2857) is a caller error, like a full inbox.
        Err(e) => Err(store_err(e)),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct CancelBody {
    workspace: String,
    project: String,
    #[serde(default)]
    message_id: Option<String>,
}

/// `POST /messages/cancel` and `POST /admin/messages/cancel`: retract pending
/// mail this project sent, one message or all of it.
pub(crate) async fn cancel(
    State(state): State<MessageState>,
    viewer: Viewer,
    actor: Actor,
    level: Option<Extension<AuthLevel>>,
    headers: HeaderMap,
    Json(req): Json<CancelBody>,
) -> Result<Reply, Reply> {
    let caller = caller_from_auth(level.as_ref().map(|Extension(level)| *level), viewer);
    let (ws, proj) = authorized_scope(
        &state,
        &req.workspace,
        &req.project,
        caller,
        ProjectAccess::Write,
    )
    .await?;
    let specific_id = parse_message_id(req.message_id.as_deref())?;
    let admission = state
        .wiki
        .authorize_operation(
            ws,
            proj,
            AdmissionOp::MessageCancel,
            actor
                .map(|Extension(actor)| actor)
                .unwrap_or_else(ActorContext::anonymous),
            skip_webhooks_for_admin_request(level, &headers),
        )
        .await
        .map_err(|e| admission_refused("cancel", e))?;
    let cancelled = state
        .writer
        .for_caller(caller, &[(ws, proj, ProjectAccess::Write)])
        .cancel_messages(ws, proj, specific_id)
        .await
        .map_err(store_err)?;
    if cancelled > 0
        && let Some(ctx) = admission.as_ref()
    {
        state.wiki.notify_operation_observers(ctx);
    }
    Ok((StatusCode::OK, Json(json!({ "cancelled": cancelled }))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grant_revoked_mid_request_answers_forbidden() {
        let (status, Json(body)) = store_err(StoreError::Forbidden("grant revoked"));
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, json!({ "error": "grant revoked" }));
        let (status, _) = store_err(StoreError::MalformedRecord("row".into()));
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }
}
