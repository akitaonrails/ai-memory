//! Receipt evidence uses synthetic rows and the real transactional writer.
use ai_memory_core::{
    AgentKind, HandoffAcceptance, HandoffState, NewHandoff, NewSession, OwnerFilter, SessionId,
};
use ai_memory_store::Store;

async fn fixture(
    store: &Store,
) -> (
    ai_memory_core::WorkspaceId,
    ai_memory_core::ProjectId,
    SessionId,
) {
    let ws = store
        .writer
        .get_or_create_workspace("receipt-workspace")
        .await
        .unwrap();
    let project = store
        .writer
        .get_or_create_project(ws, "receipt-project", None)
        .await
        .unwrap();
    let session = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: session,
            workspace_id: ws,
            project_id: project,
            agent_kind: AgentKind::Codex,
            cwd: None,
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    (ws, project, session)
}
async fn handoff(
    store: &Store,
    ws: ai_memory_core::WorkspaceId,
    project: ai_memory_core::ProjectId,
) -> HandoffAcceptance {
    let id = store
        .writer
        .insert_manual_handoff(NewHandoff {
            workspace_id: ws,
            project_id: project,
            from_session_id: None,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            cwd: None,
            summary: "synthetic-body-must-not-appear".into(),
            open_questions: vec![],
            next_steps: vec![],
            files_touched: vec!["private-synthetic-path".into()],
            owner_user: None,
        })
        .await
        .unwrap();
    HandoffAcceptance {
        handoff_id: id,
        workspace_id: ws,
        project_id: project,
        accepting_agent: AgentKind::Codex,
        accepting_session: None,
        accepting_user: None,
        owner_filter: OwnerFilter::Unattributed,
        receiving_cwd: None,
    }
}

#[tokio::test]
async fn receipt_is_atomic_durable_metadata_and_retry_does_not_reaccept() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project, session) = fixture(&store).await;
    let claim = handoff(&store, ws, project).await;
    let (won, receipt) = store
        .writer
        .accept_handoff_with_receipt(claim.clone(), session)
        .await
        .unwrap();
    assert!(won);
    let receipt = receipt.unwrap();
    let row = store
        .reader
        .handoff_by_id(claim.handoff_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.lifecycle.state, HandoffState::Accepted);
    assert_eq!(
        receipt.accepted_at,
        row.lifecycle.accepted_at.unwrap().to_string()
    );
    assert_eq!(
        row.lifecycle.accepted_by_session, None,
        "explicit accept must not spend the hook slot"
    );
    let conn = rusqlite::Connection::open(tmp.path().join("db/memory.sqlite")).unwrap();
    conn.execute(
        "UPDATE sessions SET ended_at=123 WHERE id=?1",
        rusqlite::params![session.as_bytes()],
    )
    .unwrap();
    let replay = store
        .writer
        .accept_handoff_with_receipt(claim.clone(), session)
        .await
        .unwrap();
    assert_eq!(replay, (false, Some(receipt.clone())));
    let reopened = Store::open(tmp.path()).unwrap();
    let page = reopened
        .reader
        .handoff_receipts(ws, project, session, OwnerFilter::Unattributed, 0, 50)
        .await
        .unwrap();
    assert_eq!(page.receipts, vec![receipt]);
    assert!(page.complete);
    let json = serde_json::to_string(&page).unwrap();
    for forbidden in [
        "summary",
        "synthetic-body",
        "files_touched",
        "private-synthetic-path",
        "accepted_by_user",
        "owner_user",
        "cwd",
    ] {
        assert!(!json.contains(forbidden));
    }
}

#[tokio::test]
async fn receipt_insert_failure_rolls_back_acceptance_and_retry_can_succeed() {
    for failure in ["ABORT", "IGNORE"] {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let (ws, project, session) = fixture(&store).await;
        let claim = handoff(&store, ws, project).await;
        let conn = rusqlite::Connection::open(tmp.path().join("db/memory.sqlite")).unwrap();
        let raise = if failure == "IGNORE" {
            "RAISE(IGNORE)"
        } else {
            "RAISE(ABORT,'synthetic failure')"
        };
        conn.execute_batch(&format!("CREATE TRIGGER fail_receipt BEFORE INSERT ON handoff_acceptance_receipts BEGIN SELECT {raise}; END;")).unwrap();
        assert!(
            store
                .writer
                .accept_handoff_with_receipt(claim.clone(), session)
                .await
                .is_err()
        );
        assert_eq!(
            store
                .reader
                .handoff_by_id(claim.handoff_id)
                .await
                .unwrap()
                .unwrap()
                .lifecycle
                .state,
            HandoffState::Open
        );
        assert!(
            store
                .reader
                .handoff_receipts(ws, project, session, OwnerFilter::Any, 0, 50)
                .await
                .unwrap()
                .receipts
                .is_empty()
        );
        let audits: i64 = conn
            .query_row(
                "SELECT count(*) FROM audit_log WHERE op='accept_handoff'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(audits, 0);
        conn.execute_batch("DROP TRIGGER fail_receipt").unwrap();
        assert!(
            store
                .writer
                .accept_handoff_with_receipt(claim, session)
                .await
                .unwrap()
                .0
        );
    }
}

#[tokio::test]
async fn receipt_race_has_one_winner_and_rejects_wrong_scope_owner_and_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project, session) = fixture(&store).await;
    let (_, _, other) = fixture(&store).await;
    let claim = handoff(&store, ws, project).await;
    let mut hook_claim = claim.clone();
    hook_claim.accepting_session = Some(session);
    assert!(
        store
            .writer
            .accept_handoff_with_receipt(hook_claim, session)
            .await
            .is_err()
    );
    let (a, b) = tokio::join!(
        store
            .writer
            .accept_handoff_with_receipt(claim.clone(), session),
        store
            .writer
            .accept_handoff_with_receipt(claim.clone(), other)
    );
    assert_eq!(
        [a.unwrap().0, b.unwrap().0].iter().filter(|v| **v).count(),
        1
    );
    let next = handoff(&store, ws, project).await;
    let mut wrong = next.clone();
    wrong.project_id = store
        .writer
        .get_or_create_project(ws, "foreign", None)
        .await
        .unwrap();
    assert!(
        store
            .writer
            .accept_handoff_with_receipt(wrong, session)
            .await
            .is_err()
    );
    let mut wrong = next.clone();
    wrong.accepting_agent = AgentKind::ClaudeCode;
    assert!(
        store
            .writer
            .accept_handoff_with_receipt(wrong, session)
            .await
            .is_err()
    );
    let conn = rusqlite::Connection::open(tmp.path().join("db/memory.sqlite")).unwrap();
    conn.execute(
        "UPDATE sessions SET actor_user='user:other' WHERE id=?1",
        rusqlite::params![session.as_bytes()],
    )
    .unwrap();
    assert!(
        store
            .writer
            .accept_handoff_with_receipt(next, session)
            .await
            .is_err()
    );
    assert!(
        store
            .reader
            .handoff_receipt_scope(session, OwnerFilter::Unattributed)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .reader
            .handoff_receipts(ws, project, session, OwnerFilter::Unattributed, 0, 50)
            .await
            .unwrap()
            .receipts
            .is_empty()
    );
}

#[tokio::test]
async fn receipt_pages_cover_more_than_two_hundred_and_legacy_is_not_backfilled() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project, session) = fixture(&store).await;
    let legacy = handoff(&store, ws, project).await;
    assert!(store.writer.accept_handoff(legacy).await.unwrap());
    assert!(
        store
            .reader
            .handoff_receipts(ws, project, session, OwnerFilter::Any, 0, 200)
            .await
            .unwrap()
            .receipts
            .is_empty()
    );
    for _ in 0..201 {
        let claim = handoff(&store, ws, project).await;
        assert!(
            store
                .writer
                .accept_handoff_with_receipt(claim, session)
                .await
                .unwrap()
                .0
        );
    }
    let first = store
        .reader
        .handoff_receipts(ws, project, session, OwnerFilter::Unattributed, 0, 200)
        .await
        .unwrap();
    assert_eq!(first.receipts.len(), 200);
    assert!(!first.complete);
    let second = store
        .reader
        .handoff_receipts(
            ws,
            project,
            session,
            OwnerFilter::Unattributed,
            first.next_cursor.unwrap().parse().unwrap(),
            200,
        )
        .await
        .unwrap();
    assert_eq!(second.receipts.len(), 1);
    assert!(second.complete);
    assert!(second.next_cursor.is_none());
}

#[tokio::test]
async fn receipts_follow_project_moves_merges_and_registered_session_rehoming() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project, session) = fixture(&store).await;
    let claim = handoff(&store, ws, project).await;
    let expected = store
        .writer
        .accept_handoff_with_receipt(claim, session)
        .await
        .unwrap()
        .1
        .unwrap();
    store.writer.end_session(session, None).await.unwrap();
    let target_ws = store
        .writer
        .get_or_create_workspace("receipt-target")
        .await
        .unwrap();
    store
        .writer
        .move_project_workspace(project, ws, target_ws)
        .await
        .unwrap();
    let target = store
        .writer
        .get_or_create_project(target_ws, "merged", None)
        .await
        .unwrap();
    store
        .writer
        .merge_project(target_ws, project, target, vec![], true)
        .await
        .unwrap();
    let page = store
        .reader
        .handoff_receipts(target_ws, target, session, OwnerFilter::Unattributed, 0, 50)
        .await
        .unwrap();
    assert_eq!(page.receipts, vec![expected.clone()]);
    assert!(
        store
            .reader
            .handoff_receipts(ws, project, session, OwnerFilter::Unattributed, 0, 50)
            .await
            .unwrap()
            .receipts
            .is_empty()
    );
    let destination = store
        .writer
        .get_or_create_project(target_ws, "session-target", None)
        .await
        .unwrap();
    store
        .writer
        .move_session(
            session,
            target_ws,
            destination,
            ai_memory_store::PagesMode::Move,
            None,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .reader
            .handoff_receipts(
                target_ws,
                destination,
                session,
                OwnerFilter::Unattributed,
                0,
                50
            )
            .await
            .unwrap()
            .receipts,
        vec![expected]
    );
    assert_eq!(
        store
            .reader
            .handoff_receipt_scope(session, OwnerFilter::Unattributed)
            .await
            .unwrap(),
        Some(("receipt-target".into(), "session-target".into()))
    );
    store
        .writer
        .purge_project(
            target_ws,
            target,
            "synthetic-old-scope",
            None,
            true,
            ai_memory_store::Compaction::Skip,
            ai_memory_store::PurgeMode::Commit,
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .reader
            .handoff_receipts(
                target_ws,
                destination,
                session,
                OwnerFilter::Unattributed,
                0,
                50
            )
            .await
            .unwrap()
            .receipts
            .len(),
        1,
        "purging the old baton scope must not delete a moved receiver's evidence"
    );
    store
        .writer
        .purge_project(
            target_ws,
            destination,
            "synthetic-destination",
            None,
            true,
            ai_memory_store::Compaction::Skip,
            ai_memory_store::PurgeMode::Commit,
        )
        .await
        .unwrap();
    let conn = rusqlite::Connection::open(tmp.path().join("db/memory.sqlite")).unwrap();
    let remaining: i64 = conn
        .query_row(
            "SELECT count(*) FROM handoff_acceptance_receipts",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        remaining, 0,
        "purging the owning scope deletes its evidence"
    );
}

#[tokio::test]
async fn hook_release_and_reaccept_keep_distinct_receipts_for_same_native_session() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project, session) = fixture(&store).await;
    let conn = rusqlite::Connection::open(tmp.path().join("db/memory.sqlite")).unwrap();
    conn.execute(
        "UPDATE sessions SET agent_kind='grok' WHERE id=?1",
        rusqlite::params![session.as_bytes()],
    )
    .unwrap();
    let mut claim = handoff(&store, ws, project).await;
    claim.accepting_agent = AgentKind::Grok;
    claim.accepting_session = Some(session);
    assert!(store.writer.accept_handoff(claim.clone()).await.unwrap());
    store
        .writer
        .end_lifecycle_only_session(session)
        .await
        .unwrap();
    assert_eq!(
        store
            .reader
            .handoff_by_id(claim.handoff_id)
            .await
            .unwrap()
            .unwrap()
            .lifecycle
            .state,
        HandoffState::Open
    );
    let current_history = store
        .reader
        .list_handoffs_page(
            ws,
            project,
            Some(HandoffState::Accepted),
            OwnerFilter::Unattributed,
            Some(session),
            None,
            50,
        )
        .await
        .unwrap();
    assert!(
        current_history.handoffs.is_empty(),
        "release removes the current accepted row from official history"
    );
    let retained = store
        .reader
        .handoff_receipts(ws, project, session, OwnerFilter::Unattributed, 0, 50)
        .await
        .unwrap();
    assert_eq!(
        retained.receipts.len(),
        1,
        "the first acceptance event survives release"
    );
    assert!(store.writer.accept_handoff(claim).await.unwrap());
    let page = store
        .reader
        .handoff_receipts(ws, project, session, OwnerFilter::Unattributed, 0, 50)
        .await
        .unwrap();
    assert_eq!(page.receipts.len(), 2);
    assert_ne!(page.receipts[0].receipt_id, page.receipts[1].receipt_id);
    assert_ne!(page.receipts[0].accepted_at, page.receipts[1].accepted_at);
    assert!(
        page.receipts
            .iter()
            .all(|r| r.accepted_by_session == session)
    );
}

#[tokio::test]
async fn receipt_upgrade_preserves_old_accepted_rows_without_backfill() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, project, session) = fixture(&store).await;
    let claim = handoff(&store, ws, project).await;
    let id = claim.handoff_id;
    assert!(store.writer.accept_handoff(claim).await.unwrap());
    // V123 is table-additive only. Restore the exact pre-V123 schema shape,
    // leaving a legacy accepted row, then let normal startup apply migration.
    let conn = rusqlite::Connection::open(tmp.path().join("db/memory.sqlite")).unwrap();
    conn.execute_batch("DROP TABLE handoff_acceptance_receipts; DELETE FROM refinery_schema_history WHERE version=123;").unwrap();
    drop(conn);
    drop(store);
    let upgraded = Store::open(tmp.path()).unwrap();
    assert_eq!(
        upgraded
            .reader
            .handoff_by_id(id)
            .await
            .unwrap()
            .unwrap()
            .lifecycle
            .state,
        HandoffState::Accepted
    );
    assert!(
        upgraded
            .reader
            .handoff_receipts(ws, project, session, OwnerFilter::Unattributed, 0, 50)
            .await
            .unwrap()
            .receipts
            .is_empty()
    );
}
