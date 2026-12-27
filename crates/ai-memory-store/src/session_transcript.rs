//! What managed runs stored of one session, for `purge-session`.
//!
//! `ai-memory run` imports the harness's own transcript into
//! `workstream_events`. Those rows carry the harness's native session id, not
//! `sessions.id`, so no foreign key ties them to the session a purge deletes.
//! They are matched here exactly, on the key [`SessionId::from_native`]
//! derives, plus the harness, the operator and the project. Never on time or
//! on text (#387).

use std::collections::{HashMap, HashSet};
use std::str::FromStr as _;

use ai_memory_core::{IdentityKey, ManagedRunId, ProjectId, SessionId, WorkspaceId, WorkstreamId};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::error::{StoreError, StoreResult};

/// SQL condition for an event that still says something. A purge blanks its
/// session's events instead of deleting them, and a reader has no use for
/// what is left.
pub(crate) const EVENT_HAS_TEXT: &str = "NOT (content = '' AND metadata_json = '{}')";

/// The stored transcript of one session.
#[derive(Debug, Default)]
pub(crate) struct SessionTranscript {
    /// `(workstream_id, sequence)` of every event the session produced.
    pub(crate) events: Vec<(Vec<u8>, i64)>,
    /// Every run that may have written a raw segment for the session.
    pub(crate) runs: Vec<(WorkstreamId, ManagedRunId)>,
}

/// Find the transcript of `session_id` in one project.
///
/// `self_service` is an operator purging their own session: only runs recorded
/// for that operator count. An administrator's purge also takes the runs that
/// record no operator, which is every run from before the column existed.
///
/// # Errors
/// [`StoreError::WorkstreamBusy`] while a run with an unexpired lease holds
/// the session: it is still writing the transcript.
pub(crate) fn collect(
    conn: &Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    session_id: SessionId,
    self_service: Option<&IdentityKey>,
) -> StoreResult<SessionTranscript> {
    let (agent_kind, actor_user): (String, Option<String>) = conn.query_row(
        "SELECT agent_kind, actor_user FROM sessions WHERE id = ?1",
        params![session_id.as_bytes()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let is_session = |native: &str| SessionId::from_native(native) == session_id;

    let mut runs: HashMap<ManagedRunId, WorkstreamId> = HashMap::new();
    let mut statement = conn.prepare(
        "SELECT mr.id, mr.workstream_id, mr.native_session_id, \
                mr.state = 'active' AND mr.lease_expires_at > ?6 \
         FROM managed_runs mr JOIN workstreams w ON w.id = mr.workstream_id \
         WHERE w.workspace_id = ?1 AND w.project_id = ?2 AND mr.agent_kind = ?3 \
           AND (mr.owner_user IS ?4 OR (?5 AND mr.owner_user IS NULL))",
    )?;
    let mut rows = statement.query(params![
        workspace_id.as_bytes(),
        project_id.as_bytes(),
        agent_kind,
        actor_user,
        self_service.is_none(),
        Timestamp::now().as_microsecond(),
    ])?;
    while let Some(row) = rows.next()? {
        let run = ManagedRunId::from_slice(&row.get::<_, Vec<u8>>(0)?)?;
        let workstream = WorkstreamId::from_slice(&row.get::<_, Vec<u8>>(1)?)?;
        let native: Option<String> = row.get(2)?;
        if row.get::<_, bool>(3)? && native.as_deref().is_some_and(is_session) {
            return Err(StoreError::WorkstreamBusy(
                "a managed run still holds this session; end the run, then purge".into(),
            ));
        }
        runs.insert(run, workstream);
    }
    if runs.is_empty() {
        return Ok(SessionTranscript::default());
    }
    let workstreams: HashSet<WorkstreamId> = runs.values().copied().collect();

    let mut natives = conn.prepare(
        "SELECT DISTINCT native_session_id FROM workstream_events \
         WHERE workstream_id = ?1 AND agent_kind = ?2",
    )?;
    let mut by_native = conn.prepare(
        "SELECT sequence, segment_path FROM workstream_events \
         WHERE workstream_id = ?1 AND agent_kind = ?2 AND native_session_id = ?3",
    )?;
    let mut events = Vec::new();
    for workstream in workstreams {
        let id = workstream.as_bytes();
        let found: Vec<String> = natives
            .query_map(params![id, agent_kind], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for native in found.iter().filter(|native| is_session(native)) {
            let mut rows = by_native.query(params![id, agent_kind, native])?;
            while let Some(row) = rows.next()? {
                // The segment is named after the run that imported the event,
                // which is where its operator is recorded. An event without
                // one can only be placed by its workstream.
                let segment: Option<String> = row.get(1)?;
                let ours = segment
                    .as_deref()
                    .and_then(segment_run)
                    .is_none_or(|run| runs.contains_key(&run));
                if ours {
                    events.push((id.to_vec(), row.get(0)?));
                }
            }
        }
    }
    Ok(SessionTranscript {
        events,
        runs: runs.into_iter().map(|(run, ws)| (ws, run)).collect(),
    })
}

/// Blank the events. They are not deleted: sequence numbers come from the
/// highest row, so deleting the newest rows would hand their numbers to new
/// events that a delivery cursor has already passed, and a later sync would
/// import the deleted events again.
pub(crate) fn blank_events(conn: &Connection, events: &[(Vec<u8>, i64)]) -> StoreResult<u64> {
    let mut statement = conn.prepare(
        "UPDATE workstream_events SET content = '', metadata_json = '{}' \
         WHERE workstream_id = ?1 AND sequence = ?2",
    )?;
    let mut blanked = 0;
    for (workstream, sequence) in events {
        blanked += statement.execute(params![workstream, sequence])? as u64;
    }
    Ok(blanked)
}

/// Whether `native_session_id` names a session purged from the project that
/// `workstream` belongs to, so nothing of its transcript may be stored again.
pub(crate) fn native_session_purged(
    conn: &Connection,
    workstream: &[u8],
    native_session_id: &str,
) -> StoreResult<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM purged_sessions p JOIN workstreams w \
               ON w.workspace_id = p.workspace_id AND w.project_id = p.project_id \
             WHERE w.id = ?1 AND p.session_id = ?2",
            params![
                workstream,
                SessionId::from_native(native_session_id).as_bytes()
            ],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// The run a raw segment is named after: `…/<run id>-<digest>.jsonl`.
fn segment_run(path: &str) -> Option<ManagedRunId> {
    let name = path.rsplit('/').next()?;
    let (run, _) = name.rsplit_once('-')?;
    ManagedRunId::from_str(run).ok()
}
