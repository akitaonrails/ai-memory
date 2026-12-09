//! Durable, body-free evidence of a committed handoff acceptance.
use crate::{StoreError, StoreResult};
use ai_memory_core::{
    HandoffAcceptance, HandoffId, OwnerFilter, ProjectId, SessionId, WorkspaceId,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

/// An acceptance event, not the handoff's current lifecycle state.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HandoffAcceptanceReceipt {
    /// Stable decimal identifier, also usable as a keyset cursor.
    pub receipt_id: String,
    /// Handoff accepted in this event.
    pub handoff_id: HandoffId,
    /// Recorded origin; absent when the handoff had no source session.
    pub from_session_id: Option<SessionId>,
    /// Registered receiving session checked in the claim transaction.
    pub accepted_by_session: SessionId,
    /// Harness stored on the receiving session.
    pub accepted_by: String,
    /// Commit's claim timestamp, in RFC 3339.
    pub accepted_at: String,
    /// Always `accepted`; a later release does not rewrite this event.
    pub state: &'static str,
}

/// One bounded page; completion describes this read, not a historical snapshot.
#[derive(Debug, Serialize)]
pub struct HandoffReceiptPage {
    /// Metadata only, in increasing receipt order.
    pub receipts: Vec<HandoffAcceptanceReceipt>,
    /// Continue after this id, or `None` when this read exhausted the rows.
    pub next_cursor: Option<String>,
    /// Whether this read saw all remaining matching receipts.
    pub complete: bool,
}

fn owner_sql<'a>(owner: &'a OwnerFilter, column: &str) -> (String, Option<&'a str>) {
    match owner {
        OwnerFilter::Any => (String::new(), None),
        OwnerFilter::Unattributed => (format!(" AND {column} IS NULL"), None),
        OwnerFilter::User(user) => (
            format!(" AND ({column} IS NULL OR {column} = :owner)"),
            Some(user),
        ),
    }
}

/// Resolve a registered session only, never a current-project pointer or observations.
pub(crate) fn scope(
    conn: &Connection,
    session: SessionId,
    owner: &OwnerFilter,
) -> StoreResult<Option<(String, String)>> {
    let (clause, user) = owner_sql(owner, "s.actor_user");
    let sql = format!(
        "SELECT w.name, p.name FROM sessions s JOIN workspaces w ON w.id=s.workspace_id JOIN projects p ON p.id=s.project_id WHERE s.id=:session{clause}"
    );
    let mut stmt = conn.prepare(&sql)?;
    stmt.raw_bind_parameter(
        stmt.parameter_index(":session")?.unwrap_or(1),
        session.as_bytes(),
    )?;
    if let Some(user) = user {
        stmt.raw_bind_parameter(stmt.parameter_index(":owner")?.unwrap_or(2), user)?;
    }
    Ok(stmt
        .raw_query()
        .next()?
        .map(|row| Ok::<_, rusqlite::Error>((row.get(0)?, row.get(1)?)))
        .transpose()?)
}

fn validate_receiver(
    conn: &Connection,
    a: &HandoffAcceptance,
    session: SessionId,
    require_open: bool,
) -> StoreResult<()> {
    match (&a.owner_filter, a.accepting_user.as_deref()) {
        (OwnerFilter::User(expected), Some(actual)) if expected == actual => {}
        (OwnerFilter::Any, _) | (OwnerFilter::Unattributed, None) => {}
        _ => {
            return Err(StoreError::InvalidState(
                "receipt operator does not match the authorized owner filter".into(),
            ));
        }
    }
    let receiver: Option<(String, Option<String>, bool)> = conn.query_row(
        "SELECT agent_kind, actor_user, ended_at IS NULL FROM sessions WHERE id=?1 AND workspace_id=?2 AND project_id=?3",
        params![session.as_bytes(), a.workspace_id.as_bytes(), a.project_id.as_bytes()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let Some((agent, owner, open)) = receiver else {
        return Err(StoreError::InvalidState(
            "receipt receiver is not registered in this scope".into(),
        ));
    };
    // A session id is only a coordinate. Authorization is the caller's existing
    // operator boundary, plus the registered scope and harness, never that id.
    if agent != a.accepting_agent.as_str()
        || owner
            .as_deref()
            .is_some_and(|o| Some(o) != a.accepting_user.as_deref())
    {
        return Err(StoreError::InvalidState(
            "receipt receiver does not match the authorized operator and harness".into(),
        ));
    }
    if require_open && !open {
        return Err(StoreError::InvalidState("receipt receiver is ended".into()));
    }
    Ok(())
}

/// Called only after the guarded claim, inside that same transaction.
pub(crate) fn record(
    conn: &Connection,
    a: &HandoffAcceptance,
    session: SessionId,
) -> StoreResult<()> {
    validate_receiver(conn, a, session, true)?;
    let changed = conn.execute("INSERT INTO handoff_acceptance_receipts (handoff_id,workspace_id,project_id,from_session_id,accepted_by_session,accepted_by,accepted_at,owner_user,accepted_by_user) SELECT id,workspace_id,project_id,from_session_id,?4,accepted_by,accepted_at,owner_user,accepted_by_user FROM handoffs WHERE id=?1 AND workspace_id=?2 AND project_id=?3 AND state='accepted' AND accepted_at IS NOT NULL",
        params![a.handoff_id.as_bytes(), a.workspace_id.as_bytes(), a.project_id.as_bytes(), session.as_bytes()])?;
    if changed != 1 {
        return Err(StoreError::InvalidState(
            "acceptance receipt was not persisted".into(),
        ));
    }
    Ok(())
}

fn row_receipt(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoreResult<HandoffAcceptanceReceipt>> {
    let id: i64 = row.get(0)?;
    let handoff: Vec<u8> = row.get(1)?;
    let source: Option<Vec<u8>> = row.get(2)?;
    let session: Vec<u8> = row.get(3)?;
    let agent: String = row.get(4)?;
    let at: i64 = row.get(5)?;
    Ok((|| {
        Ok(HandoffAcceptanceReceipt {
            receipt_id: id.to_string(),
            handoff_id: HandoffId::from_slice(&handoff)?,
            from_session_id: source.as_deref().map(SessionId::from_slice).transpose()?,
            accepted_by_session: SessionId::from_slice(&session)?,
            accepted_by: agent,
            accepted_at: jiff::Timestamp::from_microsecond(at)
                .map_err(|e| StoreError::InvalidState(e.to_string()))?
                .to_string(),
            state: "accepted",
        })
    })())
}

pub(crate) fn list(
    conn: &Connection,
    ws: WorkspaceId,
    project: ProjectId,
    session: SessionId,
    owner: &OwnerFilter,
    after: i64,
    limit: usize,
) -> StoreResult<HandoffReceiptPage> {
    let (owner_clause, user) = owner_sql(owner, "r.owner_user");
    let (session_clause, _) = owner_sql(owner, "s.actor_user");
    let sql = format!(
        "SELECT r.id,r.handoff_id,r.from_session_id,r.accepted_by_session,r.accepted_by,r.accepted_at FROM handoff_acceptance_receipts r JOIN sessions s ON s.id=r.accepted_by_session AND s.workspace_id=r.workspace_id AND s.project_id=r.project_id WHERE r.workspace_id=:ws AND r.project_id=:project AND r.accepted_by_session=:session AND r.id>:after{owner_clause}{session_clause} ORDER BY r.id LIMIT :limit"
    );
    let mut stmt = conn.prepare(&sql)?;
    for (name, value) in [
        (":ws", ws.as_bytes().as_slice()),
        (":project", project.as_bytes().as_slice()),
        (":session", session.as_bytes().as_slice()),
    ] {
        stmt.raw_bind_parameter(stmt.parameter_index(name)?.unwrap_or(1), value)?;
    }
    stmt.raw_bind_parameter(stmt.parameter_index(":after")?.unwrap_or(4), after)?;
    let bounded = limit.clamp(1, 200);
    stmt.raw_bind_parameter(
        stmt.parameter_index(":limit")?.unwrap_or(5),
        (bounded + 1) as i64,
    )?;
    if let Some(user) = user {
        stmt.raw_bind_parameter(stmt.parameter_index(":owner")?.unwrap_or(6), user)?;
    }
    let mut rows = stmt.raw_query();
    let mut receipts = Vec::new();
    while let Some(row) = rows.next()? {
        receipts.push(row_receipt(row)??);
    }
    let complete = receipts.len() <= bounded;
    receipts.truncate(bounded);
    let next_cursor = if complete {
        None
    } else {
        receipts.last().map(|r| r.receipt_id.clone())
    };
    Ok(HandoffReceiptPage {
        receipts,
        next_cursor,
        complete,
    })
}

/// Explicit accepts record evidence without consuming the SessionStart receiver slot.
pub(crate) fn claim(
    conn: &mut Connection,
    a: &HandoffAcceptance,
    session: SessionId,
) -> StoreResult<(bool, Option<HandoffAcceptanceReceipt>)> {
    if a.accepting_session.is_some() {
        return Err(StoreError::InvalidState(
            "explicit receipt claims must not spend the SessionStart receiver slot".into(),
        ));
    }
    let tx = conn.transaction()?;
    // Retry remains owner/scope/harness checked, even though it cannot re-deliver a body.
    validate_receiver(&tx, a, session, false)?;
    let existing = tx.query_row("SELECT id,handoff_id,from_session_id,accepted_by_session,accepted_by,accepted_at FROM handoff_acceptance_receipts WHERE handoff_id=?1 AND workspace_id=?2 AND project_id=?3 AND accepted_by_session=?4 AND accepted_by_user IS ?5 ORDER BY id DESC LIMIT 1",
        params![a.handoff_id.as_bytes(), a.workspace_id.as_bytes(), a.project_id.as_bytes(), session.as_bytes(), a.accepting_user.as_deref()], row_receipt).optional()?.transpose()?;
    if let Some(receipt) = existing {
        return Ok((false, Some(receipt)));
    }
    validate_receiver(&tx, a, session, true)?;
    let claimed = crate::ops::accept_handoff_in_transaction(&tx, a, None)?;
    let receipt = if claimed {
        record(&tx, a, session)?;
        Some(tx.query_row("SELECT id,handoff_id,from_session_id,accepted_by_session,accepted_by,accepted_at FROM handoff_acceptance_receipts WHERE handoff_id=?1 AND accepted_by_session=?2 ORDER BY id DESC LIMIT 1", params![a.handoff_id.as_bytes(), session.as_bytes()], row_receipt)??)
    } else {
        None
    };
    tx.commit()?;
    Ok((claimed, receipt))
}
