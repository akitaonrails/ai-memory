//! Explicit session reopen: an integration restore (or a harness SessionStart
//! with source=resume) turns an ended session back into an open one instead of
//! leaving `ended_at` set for a later ReEnd.

use ai_memory_core::{
    AgentKind, NewObservation, NewPage, NewSession, ObservationKind, OwnerFilter, PagePath,
    Sanitized, Sanitizer, SessionId, Tier,
};
use ai_memory_store::{
    HookIngestOptions, HookSessionAdmission, IngestObservationOutcome, SessionEndDisposition, Store,
};
use rusqlite::{Connection, params};

async fn scope(store: &Store) -> (ai_memory_core::WorkspaceId, ai_memory_core::ProjectId) {
    let ws = store
        .writer
        .get_or_create_workspace("default".to_owned())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "lifecycle".to_owned(), None)
        .await
        .unwrap();
    (ws, proj)
}

fn session(
    id: SessionId,
    ws: ai_memory_core::WorkspaceId,
    proj: ai_memory_core::ProjectId,
) -> NewSession {
    NewSession {
        occurred_at: None,
        id,
        workspace_id: ws,
        project_id: proj,
        agent_kind: AgentKind::Codex,
        cwd: Some("/repo".into()),
        actor_user: None,
        origin: None,
        lineage: None,
    }
}

fn observation(session: &NewSession, kind: ObservationKind, body: &str) -> NewObservation {
    NewObservation {
        session_id: session.id,
        workspace_id: session.workspace_id,
        project_id: session.project_id,
        kind,
        extension: None,
        source_event: None,
        title: kind.as_str().to_owned(),
        body: body.to_owned(),
        importance: 5,
        occurred_at: None,
        file_path: None,
        trust_class: None,
    }
}

fn sanitized(obs: NewObservation) -> Sanitized<NewObservation> {
    Sanitized::new(obs, &Sanitizer::builtin())
}

async fn summary_page(
    store: &Store,
    ws: ai_memory_core::WorkspaceId,
    proj: ai_memory_core::ProjectId,
    sid: SessionId,
) -> ai_memory_core::PageId {
    store
        .writer
        .upsert_page(NewPage {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new(format!("sessions/{sid}.md")).unwrap(),
            title: "summary".into(),
            body: "summary body".into(),
            tier: Tier::Episodic,
            frontmatter_json: serde_json::json!({}),
            pinned: false,
            links: Vec::new(),
            author_id: None,
            expires_at: None,
            entities: Vec::new(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap()
}

async fn ended_session(store: &Store) -> (NewSession, ai_memory_core::PageId) {
    let (ws, proj) = scope(store).await;
    let session = session(SessionId::new(), ws, proj);
    store.writer.begin_session(session.clone()).await.unwrap();
    store
        .writer
        .insert_observation(sanitized(observation(
            &session,
            ObservationKind::UserPrompt,
            "do the work",
        )))
        .await
        .unwrap();
    let page = summary_page(store, ws, proj, session.id).await;
    store
        .writer
        .end_session(session.id, Some(page))
        .await
        .unwrap();
    (session, page)
}

#[tokio::test]
async fn explicit_reopen_clears_end_state_and_makes_the_next_end_an_open_end() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (session, page) = ended_session(&store).await;
    let conn = Connection::open(store.db_path()).unwrap();
    let (ended_at, pointer, watermark): (Option<i64>, Option<Vec<u8>>, i64) = conn
        .query_row(
            "SELECT ended_at, summary_page_id, ended_observation_count \
             FROM sessions WHERE id = ?1",
            params![session.id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert!(ended_at.is_some());
    assert_eq!(pointer.as_deref(), Some(page.as_bytes().as_slice()));
    assert_eq!(watermark, 1);

    let admission = store
        .writer
        .admit_hook_session_event_with_options(
            session.clone(),
            sanitized(observation(
                &session,
                ObservationKind::SessionStart,
                "resume",
            )),
            OwnerFilter::Any,
            None,
            None,
            None,
            HookIngestOptions {
                reopen_session: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(
            admission,
            HookSessionAdmission::Observation {
                ingest: IngestObservationOutcome::Inserted(_),
                ..
            }
        ),
        "the resume observation must be admitted as an ordinary open-session event: {admission:?}"
    );

    let (ended_at, pointer, watermark): (Option<i64>, Option<Vec<u8>>, i64) = conn
        .query_row(
            "SELECT ended_at, summary_page_id, ended_observation_count \
             FROM sessions WHERE id = ?1",
            params![session.id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert!(ended_at.is_none(), "reopen must clear persisted ended_at");
    assert!(
        pointer.is_none(),
        "reopen must clear the old summary pointer so raw capture is not prunable"
    );
    assert_eq!(watermark, 0, "reopen must reset the old end watermark");
    assert_eq!(
        store
            .reader
            .session_end_disposition(
                session.id,
                session.workspace_id,
                session.project_id,
                session.agent_kind,
            )
            .await
            .unwrap(),
        SessionEndDisposition::Open,
    );

    let end = store
        .writer
        .admit_hook_session_event(
            session.clone(),
            sanitized(observation(&session, ObservationKind::SessionEnd, "done")),
            OwnerFilter::Any,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        matches!(end, HookSessionAdmission::EndOpen { .. }),
        "after an explicit reopen the next SessionEnd is EndOpen, not ReEnd: {end:?}"
    );
}

#[tokio::test]
async fn reopen_only_ignores_an_unknown_session_without_creating_one() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let session = session(SessionId::new(), ws, proj);
    let admission = store
        .writer
        .admit_hook_session_event_with_options(
            session.clone(),
            sanitized(observation(
                &session,
                ObservationKind::SessionStart,
                "resume",
            )),
            OwnerFilter::Any,
            None,
            None,
            None,
            HookIngestOptions {
                reopen_session: true,
                ignore_unknown_session: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(matches!(admission, HookSessionAdmission::IgnoredUnknown));
    let conn = Connection::open(store.db_path()).unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE id = ?1",
            params![session.id.as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0, "restore must not create an empty session row");
}

#[tokio::test]
async fn a_plain_session_start_without_a_resume_signal_keeps_the_session_ended() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (session, _) = ended_session(&store).await;
    let admission = store
        .writer
        .admit_hook_session_event(
            session.clone(),
            sanitized(observation(
                &session,
                ObservationKind::SessionStart,
                "startup",
            )),
            OwnerFilter::Any,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        admission,
        HookSessionAdmission::Observation { .. }
    ));
    let conn = Connection::open(store.db_path()).unwrap();
    let ended_at: Option<i64> = conn
        .query_row(
            "SELECT ended_at FROM sessions WHERE id = ?1",
            params![session.id.as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        ended_at.is_some(),
        "only an explicit resume signal may reopen an ended session"
    );
}
