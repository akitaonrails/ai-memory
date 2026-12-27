//! `purge-session` also removes what the session said outside its own rows:
//! the messages it sent and the transcript that managed runs imported for it
//! (#3279).
//!
//! The transcript carries the harness's native session id, never a foreign
//! key, so every test here plants neighbours that differ in one coordinate
//! and checks that they keep their text.

use ai_memory_core::{
    AgentKind, IdentityKey, ManagedRunId, MessageClaim, NewAgentMessage, NewSession,
    NewWorkstreamEvent, ProjectId, Sanitized, SessionId, WorkspaceId, WorkstreamEventKind,
};
use ai_memory_store::{
    Compaction, FinishWorkstreamRun, ManagedRunAuthority, PagesMode, PrepareWorkstreamRun,
    PurgeMode, PurgeSessionSummary, Store, StoreError, StoreResult, WorkstreamSelection,
};
use rusqlite::{Connection, params};

const NATIVE: &str = "native-purged";
const SECRET: &str = "zebracorn";

struct Fixture {
    _tmp: tempfile::TempDir,
    store: Store,
    ws: WorkspaceId,
    proj: ProjectId,
}

async fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "app", None)
        .await
        .unwrap();
    Fixture {
        _tmp: tmp,
        store,
        ws,
        proj,
    }
}

fn anonymous() -> ManagedRunAuthority {
    ManagedRunAuthority::from_auth(
        ai_memory_core::AuthLevel::Anonymous,
        None,
        None,
        &ai_memory_core::ActorContext::anonymous(),
        false,
    )
}

impl Fixture {
    async fn session(&self, native: &str, agent_kind: AgentKind, owner: Option<&str>) -> SessionId {
        let id = SessionId::from_native(native);
        self.store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id,
                workspace_id: self.ws,
                project_id: self.proj,
                agent_kind,
                cwd: None,
                actor_user: owner.map(|name| IdentityKey::User(name.into()).storage_key()),
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        id
    }

    async fn prepare(&self, proj: ProjectId, agent: AgentKind) -> ManagedRunId {
        self.store
            .writer
            .prepare_workstream_run(PrepareWorkstreamRun {
                scope_by_id: false,
                workspace_id: self.ws,
                project_id: proj,
                repo_fingerprint: "repo".into(),
                worktree_fingerprint: "worktree".into(),
                cwd: "/repo".into(),
                agent,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: WorkstreamSelection::Current,
                lease_owner: "test".into(),
            })
            .await
            .unwrap()
            .run_id
    }

    /// One finished run that imported one event, and its run id.
    async fn run(
        &self,
        proj: ProjectId,
        agent: AgentKind,
        native: &str,
        event: &str,
    ) -> ManagedRunId {
        let run = self.prepare(proj, agent).await;
        self.store
            .writer
            .finish_workstream_run(anonymous(), upload(run, agent, native, event))
            .await
            .unwrap();
        run
    }

    async fn purge(&self, id: SessionId, mode: PurgeMode) -> StoreResult<PurgeSessionSummary> {
        self.store
            .writer
            .purge_session(self.ws, self.proj, id, None, Compaction::Skip, mode)
            .await
    }

    fn sql(&self) -> Connection {
        Connection::open(self.store.db_path()).unwrap()
    }

    /// `(content, metadata_json)` of one event.
    fn event(&self, event: &str) -> (String, String) {
        self.sql()
            .query_row(
                "SELECT content, metadata_json FROM workstream_events WHERE event_id = ?1",
                params![event],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    }

    async fn send(&self, from: ProjectId, to: ProjectId, session: Option<SessionId>, body: &str) {
        let message = NewAgentMessage {
            from_workspace_id: self.ws,
            from_project_id: from,
            from_agent: AgentKind::Codex,
            from_session_id: session,
            from_owner_user: None,
            to_workspace_id: self.ws,
            to_project_id: to,
            to_agent: None,
            to_session: None,
            subject: None,
            body: body.into(),
            nature: ai_memory_core::MessageNature::Unknown,
            intent: None,
            to_environment: None,
            evidence: None,
            expires_at: None,
            broadcast: false,
        };
        self.store
            .writer
            .insert_message(Sanitized::new(
                message,
                &ai_memory_core::Sanitizer::default(),
            ))
            .await
            .unwrap();
    }

    fn message_bodies(&self) -> Vec<String> {
        self.sql()
            .prepare("SELECT body FROM agent_messages ORDER BY body")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn set_owner(&self, run: ManagedRunId, owner: Option<&str>) {
        self.sql()
            .execute(
                "UPDATE managed_runs SET owner_user = ?1 WHERE id = ?2",
                params![
                    owner.map(|name| IdentityKey::User(name.into()).storage_key()),
                    run.as_bytes()
                ],
            )
            .unwrap();
    }
}

fn upload(run: ManagedRunId, agent: AgentKind, native: &str, event: &str) -> FinishWorkstreamRun {
    FinishWorkstreamRun {
        sanitizer: ai_memory_core::Sanitizer::default(),
        run_id: run,
        native_session_id: Some(native.into()),
        source_cursor: None,
        events: vec![NewWorkstreamEvent {
            event_id: event.into(),
            agent,
            native_session_id: native.into(),
            source_record_id: None,
            kind: WorkstreamEventKind::ToolResult,
            role: Some("tool".into()),
            content: format!("{SECRET} in {event}"),
            occurred_at: None,
            metadata: serde_json::json!({ "tool_call_id": "call-1" }),
        }],
        complete: true,
        segment_path: Some(format!(
            "workstreams/w/segments/{run}-0123456789abcdef.jsonl"
        )),
        exit_code: Some(0),
    }
}

fn blank() -> (String, String) {
    (String::new(), "{}".into())
}

#[tokio::test]
async fn a_purge_clears_the_transcript_of_its_session_and_of_no_neighbour() {
    let f = fixture().await;
    let other_project = f
        .store
        .writer
        .get_or_create_project(f.ws, "other", None)
        .await
        .unwrap();
    let id = f.session(NATIVE, AgentKind::Codex, None).await;
    f.run(f.proj, AgentKind::Codex, NATIVE, "purged").await;
    f.run(f.proj, AgentKind::Codex, "native-sibling", "sibling")
        .await;
    f.run(f.proj, AgentKind::ClaudeCode, NATIVE, "other-agent")
        .await;
    f.run(other_project, AgentKind::Codex, NATIVE, "other-project")
        .await;
    let kept: Vec<_> = ["sibling", "other-agent", "other-project"]
        .map(|event| (event, f.event(event)))
        .into();

    let preview = f.purge(id, PurgeMode::Preview).await.unwrap();
    assert_eq!(preview.transcript_events_cleared, 1);
    assert_ne!(f.event("purged"), blank(), "a preview changes nothing");

    let purged = f.purge(id, PurgeMode::Commit).await.unwrap();
    assert_eq!(purged.transcript_events_cleared, 1);
    assert_eq!(
        purged.transcript_events_skipped, 1,
        "the same session in the other project"
    );
    assert_eq!(f.event("purged"), blank());
    for (event, before) in kept {
        assert_eq!(f.event(event), before, "{event} must keep its text");
    }
    // The index forgets it too, and no reader hands out the empty shell.
    let hits: i64 = f
        .sql()
        .query_row(
            "SELECT COUNT(*) FROM workstream_events_fts WHERE workstream_events_fts MATCH ?1",
            params![SECRET],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(hits, 3);
    let workstream: Vec<u8> = f
        .sql()
        .query_row(
            "SELECT workstream_id FROM workstream_events WHERE event_id = 'purged'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let workstream = ai_memory_core::WorkstreamId::from_slice(&workstream).unwrap();
    let listed: Vec<String> = f
        .store
        .reader
        .search_workstream_events(
            workstream,
            String::new(),
            10,
            ai_memory_core::Sanitizer::default(),
        )
        .await
        .unwrap()
        .into_iter()
        .map(|event| event.event_id)
        .collect();
    assert_eq!(listed, ["other-agent", "sibling"]);
    let older: Vec<String> = f
        .store
        .reader
        .workstream_events_before(
            workstream,
            i64::MAX,
            10,
            ai_memory_core::Sanitizer::default(),
        )
        .await
        .unwrap()
        .into_iter()
        .map(|event| event.event_id)
        .collect();
    assert_eq!(older.len(), 2, "{older:?}");
    assert!(!older.contains(&"purged".to_string()), "{older:?}");
    // Nor does the next run get it as context.
    let next = f.prepare(f.proj, AgentKind::ClaudeCode).await;
    let context = f
        .store
        .reader
        .managed_run_context(next, 10)
        .await
        .unwrap()
        .unwrap();
    assert!(!context.events.is_empty(), "control: the run gets context");
    assert!(
        context
            .events
            .iter()
            .all(|event| event.event_id != "purged"),
        "{context:?}"
    );
}

/// `move-session` leaves messages and transcript filed under the project they
/// came from. The messages are the session's own and go; the transcript of
/// another project stays, and the report says so.
#[tokio::test]
async fn a_moved_session_takes_its_messages_and_counts_the_transcript_left_behind() {
    let f = fixture().await;
    let target = f
        .store
        .writer
        .get_or_create_project(f.ws, "target", None)
        .await
        .unwrap();
    let id = f.session(NATIVE, AgentKind::Codex, None).await;
    let sibling = f.session("native-sibling", AgentKind::Codex, None).await;
    f.run(f.proj, AgentKind::Codex, NATIVE, "before-move").await;
    f.run(f.proj, AgentKind::Codex, "native-sibling", "sibling")
        .await;
    for (session, body) in [(id, "moved"), (sibling, "sibling")] {
        f.send(f.proj, target, Some(session), body).await;
    }
    f.sql()
        .execute(
            "UPDATE sessions SET ended_at = started_at WHERE id = ?1",
            params![id.as_bytes()],
        )
        .unwrap();
    f.store
        .writer
        .move_session(id, f.ws, target, PagesMode::Move, None, true)
        .await
        .unwrap();

    for mode in [PurgeMode::Preview, PurgeMode::Commit] {
        let purged = f
            .store
            .writer
            .purge_session(f.ws, target, id, None, Compaction::Skip, mode)
            .await
            .unwrap();
        assert_eq!(purged.messages_deleted, 1, "{mode:?}");
        assert_eq!(purged.transcript_events_cleared, 0, "{mode:?}");
        assert_eq!(purged.transcript_events_skipped, 1, "{mode:?}");
    }
    assert_eq!(f.message_bodies(), ["sibling"]);
}

/// Deleting the newest row would give its sequence number to the next event,
/// which a delivery cursor may already have passed.
#[tokio::test]
async fn a_later_sync_brings_nothing_back_and_reuses_no_sequence_number() {
    let f = fixture().await;
    let id = f.session(NATIVE, AgentKind::Codex, None).await;
    let first = f.run(f.proj, AgentKind::Codex, NATIVE, "purged").await;
    f.purge(id, PurgeMode::Commit).await.unwrap();

    // The launcher retries the finished upload, then resumes the session.
    let recovered = f
        .store
        .writer
        .recover_expired_workstream_run(
            anonymous(),
            upload(first, AgentKind::Codex, NATIVE, "purged"),
        )
        .await
        .expect("a replay after a purge is not a changed upload");
    assert!(recovered.session_purged);
    let run = f.prepare(f.proj, AgentKind::Codex).await;
    let synced = f
        .store
        .writer
        .finish_workstream_run(anonymous(), upload(run, AgentKind::Codex, NATIVE, "late"))
        .await
        .unwrap();
    assert!(synced.session_purged);
    assert_eq!(synced.imported_events, 0);
    assert_eq!(f.event("purged"), blank());

    // Another session in the same workstream still syncs, after the old rows.
    let run = f.prepare(f.proj, AgentKind::Codex).await;
    let next = f
        .store
        .writer
        .finish_workstream_run(
            anonymous(),
            upload(run, AgentKind::Codex, "native-next", "next"),
        )
        .await
        .unwrap();
    assert!(!next.session_purged);
    assert_eq!(next.imported_events, 1);
    assert_eq!(next.latest_sequence, 2);
}

#[tokio::test]
async fn a_live_run_holds_its_session_until_the_lease_ends() {
    let f = fixture().await;
    let id = f.session(NATIVE, AgentKind::Codex, None).await;
    let sibling = f.session("native-sibling", AgentKind::Codex, None).await;
    let run = f.prepare(f.proj, AgentKind::Codex).await;
    let mut partial = upload(run, AgentKind::Codex, NATIVE, "purged");
    partial.complete = false;
    partial.exit_code = None;
    f.store
        .writer
        .finish_workstream_run(anonymous(), partial)
        .await
        .unwrap();

    for mode in [PurgeMode::Preview, PurgeMode::Commit] {
        let refused = f.purge(id, mode).await.unwrap_err();
        assert!(
            matches!(refused, StoreError::WorkstreamBusy(_)),
            "{refused}"
        );
    }
    assert_ne!(f.event("purged"), blank());
    f.purge(sibling, PurgeMode::Commit)
        .await
        .expect("a session the run does not hold can be purged");

    f.sql()
        .execute("UPDATE managed_runs SET lease_expires_at = 1", [])
        .unwrap();
    f.purge(id, PurgeMode::Commit).await.unwrap();
    assert_eq!(f.event("purged"), blank());
}

/// An operator reaches only runs recorded for them. An administrator also
/// takes runs that record nobody, which every run from before V71 is.
#[tokio::test]
async fn the_operator_of_the_run_must_match() {
    let f = fixture().await;
    let id = f.session(NATIVE, AgentKind::Codex, Some("alice")).await;
    for (event, owner) in [
        ("alice", Some("alice")),
        ("bob", Some("bob")),
        ("nobody", None),
    ] {
        let run = f.run(f.proj, AgentKind::Codex, NATIVE, event).await;
        f.set_owner(run, owner);
    }
    let alice = f
        .store
        .writer
        .create_human_user(
            ai_memory_core::NewUser {
                username: "alice".into(),
                name: None,
                email: None,
            },
            ai_memory_core::UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    let own = f
        .store
        .writer
        .purge_owned_session(
            f.ws,
            f.proj,
            id,
            IdentityKey::User("alice".into()),
            Some(alice),
            PurgeMode::Preview,
        )
        .await
        .unwrap();
    assert_eq!(own.transcript_events_cleared, 1);
    assert_eq!(own.transcript_events_skipped, 2);

    let admin = f.purge(id, PurgeMode::Commit).await.unwrap();
    assert_eq!(admin.transcript_events_cleared, 2);
    assert_eq!(admin.transcript_events_skipped, 1);
    assert_eq!(f.event("alice"), blank());
    assert_eq!(f.event("nobody"), blank());
    assert_ne!(f.event("bob"), blank());
}

#[tokio::test]
async fn a_purge_deletes_messages_the_session_sent_and_keeps_those_it_claimed() {
    let f = fixture().await;
    let peer = f
        .store
        .writer
        .get_or_create_project(f.ws, "peer", None)
        .await
        .unwrap();
    let id = f.session(NATIVE, AgentKind::Codex, None).await;
    let sibling = f.session("native-sibling", AgentKind::Codex, None).await;
    f.send(f.proj, peer, Some(id), "sent, claimed").await;
    let claim = |ws, proj, session_id| MessageClaim {
        workspace_id: ws,
        project_id: proj,
        claiming_agent: AgentKind::Codex,
        claiming_session: session_id,
        claiming_environment: None,
        claiming_user: None,
    };
    f.store
        .writer
        .pop_message(claim(f.ws, peer, None), None)
        .await
        .unwrap()
        .expect("the peer claims the first message");
    f.send(f.proj, peer, Some(id), "sent, pending").await;
    f.send(f.proj, peer, Some(sibling), "sibling").await;
    f.send(peer, f.proj, None, "received").await;
    f.store
        .writer
        .pop_message(claim(f.ws, f.proj, Some(id)), None)
        .await
        .unwrap()
        .expect("the session claims a message");

    let preview = f.purge(id, PurgeMode::Preview).await.unwrap();
    assert_eq!(preview.messages_deleted, 2);
    let purged = f.purge(id, PurgeMode::Commit).await.unwrap();
    assert_eq!(purged.messages_deleted, 2);
    assert_eq!(f.message_bodies(), ["received", "sibling"]);
}
