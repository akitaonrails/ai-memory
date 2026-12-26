//! Integration tests for the cross-project agent message inbox/queue (V64).
//!
//! The behaviours pinned here are the ones that make cross-project messaging
//! safe: it crosses the per-project isolation boundary on purpose, so a project
//! must only ever see mail addressed TO it or sent FROM it; a message is popped
//! exactly once (the handoff claim-once discipline); the sender can retract but
//! the recipient cannot cancel someone else's outbox; an unknown recipient is a
//! caller error handled above this layer (the store trusts resolved ids); and a
//! recipient inbox is bounded so a flood cannot exhaust its context/storage.

use ai_memory_core::{
    AgentKind, MessageBox, MessageClaim, MessageIntent, MessageNature, MessageState,
    NewAgentMessage, ProjectId, SessionId, WorkspaceId,
};
use ai_memory_store::{MAX_PENDING_INBOX_MESSAGES, MessagePurgeScope, PurgeMode, Store};

async fn project(store: &Store, workspace: &str, project: &str) -> (WorkspaceId, ProjectId) {
    let ws = store
        .writer
        .get_or_create_workspace(workspace.to_string())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, project.to_string(), None)
        .await
        .unwrap();
    (ws, proj)
}

#[tokio::test]
async fn measured_messages_require_evidence_at_the_store_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;

    let mut measured = message(a, b, "the benchmark improved");
    measured.nature = MessageNature::Measured;
    measured.evidence = Some("   ".into());
    let error = store
        .writer
        .insert_message(sanitized(measured))
        .await
        .expect_err("blank evidence must not support a measured claim");
    assert!(error.to_string().contains("evidence_required"), "{error}");

    let mut inferred = message(a, b, "the lock probably expired");
    inferred.nature = MessageNature::Inferred;
    let id = store
        .writer
        .insert_message(sanitized(inferred))
        .await
        .unwrap();
    let listed = store
        .reader
        .list_messages(b.0, b.1, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
    assert_eq!(listed[0].nature, MessageNature::Inferred);
    assert_eq!(listed[0].evidence, None);
}

#[tokio::test]
async fn message_evidence_is_bounded_at_the_store_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;
    let mut measured = message(a, b, "the benchmark improved");
    measured.nature = MessageNature::Measured;
    measured.evidence = Some("x".repeat(8_000));
    store
        .writer
        .insert_message(sanitized(measured))
        .await
        .unwrap();

    let listed = store
        .reader
        .list_messages(b.0, b.1, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert_eq!(listed[0].evidence.as_deref().unwrap().len(), 4 * 1024);
}

#[tokio::test]
async fn pre_tag_rows_read_as_unknown_without_evidence() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;
    let id = ai_memory_core::MessageId::new();
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "INSERT INTO agent_messages (id, from_workspace_id, from_project_id, from_agent, \
             to_workspace_id, to_project_id, body, state, created_at) \
             VALUES (?1, ?2, ?3, 'other', ?4, ?5, 'legacy', 'pending', ?6)",
            rusqlite::params![
                id.as_bytes(),
                a.0.as_bytes(),
                a.1.as_bytes(),
                b.0.as_bytes(),
                b.1.as_bytes(),
                jiff::Timestamp::now().as_microsecond(),
            ],
        )
        .unwrap();

    let listed = store
        .reader
        .list_messages(b.0, b.1, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].nature, MessageNature::Unknown);
    assert_eq!(listed[0].evidence, None);
}

/// A sender-declared intent (#2986) is stored as sent and comes back on the
/// listing and the pop; a message sent without one, or written before V127,
/// stays unclassified (`None`) instead of being given a default.
#[tokio::test]
async fn sender_declared_intent_round_trips_and_absent_stays_unclassified() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;

    let mut ask = message(a, b, "please rerun the tests");
    ask.intent = Some(MessageIntent::ActionRequested);
    let ask_id = store.writer.insert_message(sanitized(ask)).await.unwrap();
    let mut report = message(a, b, "tests passed");
    report.intent = Some(MessageIntent::Information);
    let report_id = store
        .writer
        .insert_message(sanitized(report))
        .await
        .unwrap();
    let silent_id = store
        .writer
        .insert_message(sanitized(message(a, b, "no intent given")))
        .await
        .unwrap();

    let listed = store
        .reader
        .list_messages(b.0, b.1, MessageBox::Inbox, 50)
        .await
        .unwrap();
    let intent_of = |id| listed.iter().find(|m| m.id == id).unwrap().intent;
    assert_eq!(intent_of(ask_id), Some(MessageIntent::ActionRequested));
    assert_eq!(intent_of(report_id), Some(MessageIntent::Information));
    assert_eq!(intent_of(silent_id), None);
    let wire = serde_json::to_value(listed.iter().find(|m| m.id == silent_id).unwrap()).unwrap();
    assert_eq!(wire["intent"], serde_json::Value::Null, "{wire}");

    let popped = store
        .writer
        .pop_message(claim(b), Some(ask_id))
        .await
        .unwrap()
        .expect("the action request pops");
    assert_eq!(popped.intent, Some(MessageIntent::ActionRequested));
    assert_eq!(
        serde_json::to_value(&popped).unwrap()["intent"],
        "action_requested"
    );
}

fn message(
    from: (WorkspaceId, ProjectId),
    to: (WorkspaceId, ProjectId),
    body: &str,
) -> NewAgentMessage {
    NewAgentMessage {
        from_workspace_id: from.0,
        from_project_id: from.1,
        from_agent: AgentKind::Other,
        from_session_id: None,
        from_owner_user: None,
        to_workspace_id: to.0,
        to_project_id: to.1,
        to_agent: None,
        to_session: None,
        subject: Some("need a thing".into()),
        body: body.into(),
        nature: ai_memory_core::MessageNature::Unknown,
        intent: None,
        to_environment: None,
        evidence: None,
        expires_at: None,
        broadcast: false,
    }
}

fn claim(to: (WorkspaceId, ProjectId)) -> MessageClaim {
    MessageClaim {
        workspace_id: to.0,
        project_id: to.1,
        claiming_agent: AgentKind::Other,
        claiming_session: None,
        claiming_environment: None,
        claiming_user: None,
    }
}

#[tokio::test]
async fn addressed_messages_are_claimed_once_only_by_the_selected_harness() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let mut directed = message(a, b, "for codex");
    directed.to_agent = Some(AgentKind::Codex);
    let id = store
        .writer
        .insert_message(sanitized(directed))
        .await
        .unwrap();
    let mut wrong = claim(b);
    wrong.claiming_agent = AgentKind::ClaudeCode;
    assert!(
        store
            .writer
            .pop_message(wrong.clone(), None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .writer
            .pop_message(wrong, Some(id))
            .await
            .unwrap()
            .is_none()
    );
    let shared = store
        .writer
        .insert_message(sanitized(message(a, b, "shared")))
        .await
        .unwrap();
    assert_eq!(
        store
            .writer
            .pop_message(claim(b), None)
            .await
            .unwrap()
            .unwrap()
            .id,
        shared
    );
    let mut correct = claim(b);
    correct.claiming_agent = AgentKind::Codex;
    let (left, right) = tokio::join!(
        store.writer.pop_message(correct.clone(), Some(id)),
        store.writer.pop_message(correct, Some(id))
    );
    let claimed: Vec<_> = [left.unwrap(), right.unwrap()]
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].to_agent, Some(AgentKind::Codex));
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        0
    );
}

async fn session(store: &Store, at: (WorkspaceId, ProjectId), agent: AgentKind) -> SessionId {
    let id = SessionId::new();
    store
        .writer
        .begin_session(ai_memory_core::NewSession {
            occurred_at: None,
            id,
            workspace_id: at.0,
            project_id: at.1,
            agent_kind: agent,
            cwd: Some("/repo".into()),
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    id
}

/// Two sessions of one harness share a project (#2745). Mail addressed to
/// session A is invisible to session B by queue pop and by id, and to a claim
/// that names no session; A alone claims it. Shared mail still reaches B, and
/// the per-session notice count follows the same predicate.
#[tokio::test]
async fn session_addressed_mail_is_claimed_only_by_that_session() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let session_a = session(&store, b, AgentKind::Codex).await;
    let session_b = session(&store, b, AgentKind::Codex).await;
    let mut directed = message(a, b, "for session a");
    directed.to_agent = Some(AgentKind::Codex);
    directed.to_session = Some(session_a);
    let id = store
        .writer
        .insert_message(sanitized(directed))
        .await
        .unwrap();

    let as_session = |sid: Option<SessionId>| {
        let mut c = claim(b);
        c.claiming_agent = AgentKind::Codex;
        c.claiming_session = sid;
        c
    };
    for intruder in [Some(session_b), None] {
        assert!(
            store
                .writer
                .pop_message(as_session(intruder), None)
                .await
                .unwrap()
                .is_none(),
            "a queue pop by {intruder:?} must not reach session A's mail"
        );
        assert!(
            store
                .writer
                .pop_message(as_session(intruder), Some(id))
                .await
                .unwrap()
                .is_none(),
            "a pop by id from {intruder:?} must not reach session A's mail"
        );
    }
    let count = |sid| {
        store
            .reader
            .pending_messages_for_agent(b.0, b.1, AgentKind::Codex, sid)
    };
    assert_eq!(count(Some(session_b)).await.unwrap(), 0);
    assert_eq!(count(None).await.unwrap(), 0);
    assert_eq!(count(Some(session_a)).await.unwrap(), 1);

    // Control: shared mail is still claimable by session B.
    let shared = store
        .writer
        .insert_message(sanitized(message(a, b, "shared")))
        .await
        .unwrap();
    assert_eq!(count(Some(session_b)).await.unwrap(), 1);
    let popped = store
        .writer
        .pop_message(as_session(Some(session_b)), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(popped.id, shared);
    assert_eq!(popped.to_session, None);

    let listed = store
        .reader
        .list_messages(b.0, b.1, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].to_session, Some(session_a));

    let popped = store
        .writer
        .pop_message(as_session(Some(session_a)), None)
        .await
        .unwrap()
        .expect("session A claims its own mail");
    assert_eq!(popped.id, id);
    assert_eq!(popped.to_session, Some(session_a));
}

/// Mail queued before V120 has no session address and stays claimable by any
/// session of the project, the behaviour it was sent under (#2745).
#[tokio::test]
async fn mail_queued_before_session_addressing_stays_shared() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let sid = session(&store, b, AgentKind::Codex).await;
    let id = ai_memory_core::MessageId::new();
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "INSERT INTO agent_messages (id, from_workspace_id, from_project_id, from_agent, \
             to_workspace_id, to_project_id, body, state, created_at) \
             VALUES (?1, ?2, ?3, 'other', ?4, ?5, 'legacy', 'pending', ?6)",
            rusqlite::params![
                id.as_bytes(),
                a.0.as_bytes(),
                a.1.as_bytes(),
                b.0.as_bytes(),
                b.1.as_bytes(),
                jiff::Timestamp::now().as_microsecond(),
            ],
        )
        .unwrap();
    let mut c = claim(b);
    c.claiming_session = Some(sid);
    let popped = store.writer.pop_message(c, None).await.unwrap().unwrap();
    assert_eq!((popped.id, popped.to_session), (id, None));
}

/// The core queue contract: A sends to B, B pops it exactly once, a second pop
/// finds nothing.
#[tokio::test]
async fn send_then_pop_delivers_exactly_once() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;

    store
        .writer
        .insert_message(sanitized(message(a, b, "please add the export endpoint")))
        .await
        .unwrap();

    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        1
    );

    let first = store.writer.pop_message(claim(b), None).await.unwrap();
    let popped = first.expect("B pops the pending message");
    assert_eq!(popped.body, "please add the export endpoint");
    assert_eq!(popped.origin.from_project_id, a.1);

    // Consumed: the inbox is empty and a second pop returns nothing.
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        0
    );
    assert!(
        store
            .writer
            .pop_message(claim(b), None)
            .await
            .unwrap()
            .is_none(),
        "a claimed message must not be poppable again"
    );
}

/// Isolation: a message addressed to B is invisible to a third project C, both
/// in C's inbox listing and when C tries to pop.
#[tokio::test]
async fn a_message_is_only_visible_to_its_recipient() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;
    let c = project(&store, "default", "project-c").await;

    store
        .writer
        .insert_message(sanitized(message(a, b, "for B only")))
        .await
        .unwrap();

    assert_eq!(
        store.reader.pending_message_count(c.0, c.1).await.unwrap(),
        0
    );
    assert!(
        store
            .reader
            .list_messages(c.0, c.1, MessageBox::Inbox, 50)
            .await
            .unwrap()
            .is_empty(),
        "C must not see mail addressed to B"
    );
    assert!(
        store
            .writer
            .pop_message(claim(c), None)
            .await
            .unwrap()
            .is_none(),
        "C must not be able to pop B's mail"
    );

    // B does see it.
    let inbox = store
        .reader
        .list_messages(b.0, b.1, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].body, "for B only");
}

/// The sender sees its message in its OUTBOX and can cancel it; once cancelled
/// it is no longer poppable by the recipient.
#[tokio::test]
async fn sender_can_cancel_a_pending_message_before_it_is_popped() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;

    store
        .writer
        .insert_message(sanitized(message(a, b, "never mind soon")))
        .await
        .unwrap();

    let outbox = store
        .reader
        .list_messages(a.0, a.1, MessageBox::Outbox, 50)
        .await
        .unwrap();
    assert_eq!(outbox.len(), 1, "A sees its own pending outbound message");

    let cancelled = store.writer.cancel_messages(a.0, a.1, None).await.unwrap();
    assert_eq!(cancelled, 1);

    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        0
    );
    assert!(
        store
            .writer
            .pop_message(claim(b), None)
            .await
            .unwrap()
            .is_none(),
        "a cancelled message must not be delivered"
    );
}

/// Cancel is scoped to the SENDER coordinate: the recipient cannot clear the
/// mail it received by calling cancel from its own project.
#[tokio::test]
async fn recipient_cannot_cancel_the_senders_outbox() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;

    store
        .writer
        .insert_message(sanitized(message(a, b, "do the work")))
        .await
        .unwrap();

    // B calls cancel scoped to its own project — it has no outbox mail, so
    // nothing is cancelled and A's message survives.
    let cancelled = store.writer.cancel_messages(b.0, b.1, None).await.unwrap();
    assert_eq!(
        cancelled, 0,
        "B cancelling its own outbox must not touch A's mail"
    );
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        1
    );

    let popped = store.writer.pop_message(claim(b), None).await.unwrap();
    assert_eq!(
        popped.expect("A's message is still deliverable").body,
        "do the work"
    );
}

/// The sibling of `recipient_cannot_cancel_the_senders_outbox` for the
/// specific-id path: the existing test only exercises whole-outbox cancel
/// (`specific_id: None`), which is scoped by `from_workspace_id`/
/// `from_project_id` alone and would still refuse B even if the id-scoped
/// branch dropped that guard. This targets B's exact knowledge of A's
/// message id directly, so it can only pass if the id-scoped `UPDATE` also
/// carries the sender-coordinate `AND from_workspace_id = ... AND
/// from_project_id = ...` guard.
#[tokio::test]
async fn recipient_cannot_cancel_a_specific_message_by_id() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;

    let a_msg_id = store
        .writer
        .insert_message(sanitized(message(a, b, "A's own message")))
        .await
        .unwrap();

    // B knows the exact id (e.g. from its own inbox listing) but must not be
    // able to cancel A's outbound message by targeting it directly.
    let cancelled = store
        .writer
        .cancel_messages(b.0, b.1, Some(a_msg_id))
        .await
        .unwrap();
    assert_eq!(
        cancelled, 0,
        "B cancelling A's message by exact id must not touch it"
    );

    let popped = store
        .writer
        .pop_message(claim(b), Some(a_msg_id))
        .await
        .unwrap();
    assert_eq!(
        popped
            .expect("A's message must still be pending and poppable by B")
            .body,
        "A's own message"
    );

    // Control: A cancelling its OWN message by the same exact id succeeds.
    let a_msg_id_2 = store
        .writer
        .insert_message(sanitized(message(a, b, "A's second message")))
        .await
        .unwrap();
    let cancelled_by_owner = store
        .writer
        .cancel_messages(a.0, a.1, Some(a_msg_id_2))
        .await
        .unwrap();
    assert_eq!(
        cancelled_by_owner, 1,
        "A cancelling its own message by exact id must succeed"
    );
    assert!(
        store
            .writer
            .pop_message(claim(b), Some(a_msg_id_2))
            .await
            .unwrap()
            .is_none(),
        "a cancelled message must not be delivered"
    );
}

/// Popping by an explicit id claims that specific message; FIFO otherwise.
#[tokio::test]
async fn pop_can_target_a_specific_message_id() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;

    let _first = store
        .writer
        .insert_message(sanitized(message(a, b, "first")))
        .await
        .unwrap();
    let second = store
        .writer
        .insert_message(sanitized(message(a, b, "second")))
        .await
        .unwrap();

    let popped = store
        .writer
        .pop_message(claim(b), Some(second))
        .await
        .unwrap()
        .expect("the requested message is popped");
    assert_eq!(popped.body, "second");
    assert_eq!(popped.id, second);

    // The other one is still pending.
    let remaining = store
        .reader
        .list_messages(b.0, b.1, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].body, "first");
}

/// Two racing pops of the SAME pending message must not both claim it: the
/// baton claim-once discipline this module's own doc comment promises. Both
/// calls are dispatched together via `tokio::join!` so their `WriteCmd`s land
/// on the single-writer actor back-to-back, exercising the real
/// `state = 'pending'` guards in `pop_message_in_transaction` rather than
/// relying on test-side sequencing to keep them apart.
#[tokio::test]
async fn concurrent_pops_of_one_message_deliver_it_exactly_once() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;

    let id = store
        .writer
        .insert_message(sanitized(message(a, b, "only one winner")))
        .await
        .unwrap();

    // Targeted by exact id (rather than `None`/FIFO) so the race exercises
    // Guard 1 + Guard 2 in `pop_message_in_transaction` directly, instead of
    // being pre-filtered by the FIFO candidate selection's own `state =
    // 'pending'` clause before either guard runs.
    let writer1 = store.writer.clone();
    let writer2 = store.writer.clone();
    let (r1, r2) = tokio::join!(
        writer1.pop_message(claim(b), Some(id)),
        writer2.pop_message(claim(b), Some(id)),
    );
    let r1 = r1.unwrap();
    let r2 = r2.unwrap();

    let winners = [&r1, &r2].into_iter().filter(|r| r.is_some()).count();
    assert_eq!(
        winners, 1,
        "exactly one of two concurrent pops must claim the message: {r1:?} / {r2:?}",
    );
}

/// A full recipient inbox rejects new sends so a flood cannot exhaust the
/// recipient's context or storage.
#[tokio::test]
async fn a_full_inbox_rejects_further_sends() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;

    for i in 0..MAX_PENDING_INBOX_MESSAGES {
        store
            .writer
            .insert_message(sanitized(message(a, b, &format!("msg {i}"))))
            .await
            .unwrap();
    }
    let err = store
        .writer
        .insert_message(sanitized(message(a, b, "one too many")))
        .await
        .expect_err("a full inbox must reject the next send");
    assert!(
        err.to_string().contains("full"),
        "the rejection should explain the inbox is full: {err}"
    );

    // Popping one frees a slot so a send succeeds again.
    store
        .writer
        .pop_message(claim(b), None)
        .await
        .unwrap()
        .unwrap();
    store
        .writer
        .insert_message(sanitized(message(a, b, "now there is room")))
        .await
        .expect("a send succeeds once the inbox drops below the cap");
}

/// `[messaging] inbox_capacity` (#3011) replaces the 256 default for every
/// inbox the writer serves. A capacity set above the ceiling is clamped, a
/// lowered one refuses new mail without removing any, and the reader's usage
/// count is the one the send checks (held mail included).
#[tokio::test]
async fn a_configured_inbox_capacity_bounds_sends_and_lowering_it_keeps_mail() {
    let tmp = tempfile::tempdir().unwrap();
    let mut store = Store::open(tmp.path()).unwrap();
    store.writer.set_inbox_capacity(u64::MAX);
    assert_eq!(
        store.writer.inbox_capacity(),
        ai_memory_core::INBOX_CAPACITY_CEILING,
        "an operator can raise the bound, never remove it"
    );
    store.writer.set_inbox_capacity(4);
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;
    let c = project(&store, "default", "project-c").await;

    let mut ids = Vec::new();
    for i in 0..4 {
        ids.push(
            store
                .writer
                .insert_message(sanitized(message(a, b, &format!("msg {i}"))))
                .await
                .unwrap(),
        );
    }
    let err = store
        .writer
        .insert_message(sanitized(message(a, b, "one too many")))
        .await
        .expect_err("the fifth send exceeds a capacity of four");
    assert!(
        err.to_string().contains("capacity 4"),
        "the refusal names the configured capacity: {err}"
    );
    store
        .writer
        .begin_message_edit(b.0, b.1, ids[0])
        .await
        .unwrap()
        .expect("held");
    assert_eq!(store.reader.inbox_capacity_used(b.0, b.1).await.unwrap(), 4);
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        3
    );
    // Control: the bound is per recipient, so another inbox still receives.
    store
        .writer
        .insert_message(sanitized(message(a, c, "other inbox")))
        .await
        .expect("a full inbox does not block other recipients");

    // Lowering the capacity below what the inbox holds keeps every message
    // and refuses new ones until the inbox drains under the new bound.
    store.writer.set_inbox_capacity(2);
    store
        .writer
        .insert_message(sanitized(message(a, b, "over the lowered bound")))
        .await
        .expect_err("an inbox over a lowered capacity refuses new mail");
    assert_eq!(store.reader.inbox_capacity_used(b.0, b.1).await.unwrap(), 4);
    for _ in 0..3 {
        store
            .writer
            .pop_message(claim(b), None)
            .await
            .unwrap()
            .expect("existing mail stays claimable");
    }
    assert_eq!(store.reader.inbox_capacity_used(b.0, b.1).await.unwrap(), 1);
    store
        .writer
        .insert_message(sanitized(message(a, b, "room again")))
        .await
        .expect("below the lowered capacity a send succeeds");
}

#[tokio::test]
async fn a_held_message_keeps_its_slot_in_a_full_inbox() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;

    let mut ids = Vec::new();
    for i in 0..MAX_PENDING_INBOX_MESSAGES {
        ids.push(
            store
                .writer
                .insert_message(sanitized(message(a, b, &format!("msg {i}"))))
                .await
                .unwrap(),
        );
    }
    store
        .writer
        .begin_message_edit(b.0, b.1, ids[0])
        .await
        .unwrap()
        .expect("the first message can be held");
    store
        .writer
        .insert_message(sanitized(message(a, b, "sent while one is held")))
        .await
        .expect_err("holding a message must not free a slot in a full inbox");

    assert!(
        store
            .writer
            .finish_message_edit(b.0, b.1, ids[0], None)
            .await
            .unwrap()
    );
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        MAX_PENDING_INBOX_MESSAGES
    );

    store
        .writer
        .pop_message(claim(b), None)
        .await
        .unwrap()
        .unwrap();
    store
        .writer
        .insert_message(sanitized(message(a, b, "now there is room")))
        .await
        .expect("a pop still frees a slot");
}

/// The held total behind the web inbox notice counts only the recipient's own
/// held mail: never its pending mail, and never mail it sent that the other
/// project holds (#3025).
#[tokio::test]
async fn editing_message_count_counts_only_the_recipients_held_mail() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "other", "project-b").await;

    let mut to_b = Vec::new();
    for i in 0..3 {
        to_b.push(
            store
                .writer
                .insert_message(sanitized(message(a, b, &format!("to b {i}"))))
                .await
                .unwrap(),
        );
    }
    let to_a = store
        .writer
        .insert_message(sanitized(message(b, a, "to a")))
        .await
        .unwrap();
    for (recipient, id) in [(b, to_b[0]), (b, to_b[1]), (a, to_a)] {
        store
            .writer
            .begin_message_edit(recipient.0, recipient.1, id)
            .await
            .unwrap()
            .expect("a pending message can be held");
    }

    assert_eq!(
        store.reader.editing_message_count(b.0, b.1).await.unwrap(),
        2
    );
    assert_eq!(
        store.reader.editing_message_count(a.0, a.1).await.unwrap(),
        1
    );
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        1
    );
}

/// Repeating hold, send, release cannot grow a full inbox past its cap, and
/// counting held mail toward the cap never puts it back in the queue: while held
/// it stays out of the pending count and cannot be popped, even by id (#2884).
#[tokio::test]
async fn hold_send_release_cycles_cannot_grow_a_full_inbox() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;
    let other = project(&store, "default", "project-c").await;

    let mut ids = Vec::new();
    for i in 0..MAX_PENDING_INBOX_MESSAGES {
        ids.push(
            store
                .writer
                .insert_message(sanitized(message(a, b, &format!("msg {i}"))))
                .await
                .unwrap(),
        );
    }
    for (round, &held) in ids.iter().take(3).enumerate() {
        store
            .writer
            .begin_message_edit(b.0, b.1, held)
            .await
            .unwrap()
            .expect("a pending message can be held");
        assert_eq!(
            store.reader.pending_message_count(b.0, b.1).await.unwrap(),
            MAX_PENDING_INBOX_MESSAGES - 1,
            "the notice count still excludes the held message"
        );
        assert!(
            store
                .writer
                .pop_message(claim(b), Some(held))
                .await
                .unwrap()
                .is_none(),
            "a held message stays unclaimable while it counts toward the cap"
        );
        let err = store
            .writer
            .insert_message(sanitized(message(a, b, &format!("flood {round}"))))
            .await
            .expect_err("a held message must not free a slot");
        assert!(err.to_string().contains("full"), "{err}");
        assert!(
            store
                .writer
                .finish_message_edit(b.0, b.1, held, None)
                .await
                .unwrap()
        );
        assert_eq!(
            store.reader.pending_message_count(b.0, b.1).await.unwrap(),
            MAX_PENDING_INBOX_MESSAGES,
            "round {round}: releasing the edit leaves the inbox at its cap"
        );
    }

    // Control: the cap is per recipient, so a held message in b's inbox does not
    // block mail to another project.
    store
        .writer
        .begin_message_edit(b.0, b.1, ids[0])
        .await
        .unwrap()
        .expect("a pending message can be held");
    store
        .writer
        .insert_message(sanitized(message(a, other, "elsewhere")))
        .await
        .expect("another recipient's inbox is unaffected");
}

/// A message being edited leaves the queue: it cannot be popped, counted or held
/// twice, and only its own recipient project can hold, save or release it.
#[tokio::test]
async fn a_message_being_edited_leaves_the_queue_until_it_is_saved() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let other = project(&store, "team", "other").await;
    let other_workspace = project(&store, "other-team", "receiver").await;
    let id = store
        .writer
        .insert_message(sanitized(message(a, b, "first draft")))
        .await
        .unwrap();

    for foreign in [other, other_workspace] {
        assert!(
            store
                .writer
                .begin_message_edit(foreign.0, foreign.1, id)
                .await
                .unwrap()
                .is_none(),
            "another project or workspace cannot hold the message"
        );
    }
    for replacement in [None, Some(("unheld", "unheld"))] {
        assert!(
            !store
                .writer
                .finish_message_edit(b.0, b.1, id, replacement.map(|(s, b)| edit(s, b)))
                .await
                .unwrap(),
            "save and release require a held message"
        );
    }
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        1
    );

    let held = store
        .writer
        .begin_message_edit(b.0, b.1, id)
        .await
        .unwrap()
        .expect("a pending message can be held");
    assert_eq!(held.body, "first draft");
    assert_eq!(held.state, MessageState::Editing);
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        0
    );
    assert!(
        store
            .writer
            .pop_message(claim(b), None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .writer
            .pop_message(claim(b), Some(id))
            .await
            .unwrap()
            .is_none(),
        "a held message cannot be popped even by id"
    );
    assert!(
        store
            .writer
            .begin_message_edit(b.0, b.1, id)
            .await
            .unwrap()
            .is_none(),
        "a held message cannot be held again"
    );
    for foreign in [other, other_workspace] {
        for replacement in [None, Some(("foreign", "foreign"))] {
            assert!(
                !store
                    .writer
                    .finish_message_edit(
                        foreign.0,
                        foreign.1,
                        id,
                        replacement.map(|(s, b)| edit(s, b)),
                    )
                    .await
                    .unwrap(),
                "another project or workspace cannot save or release the held message"
            );
        }
    }

    assert!(
        store
            .writer
            .finish_message_edit(b.0, b.1, id, Some(edit("new subject", "second draft")),)
            .await
            .unwrap()
    );
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        1
    );
    let popped = store
        .writer
        .pop_message(claim(b), None)
        .await
        .unwrap()
        .expect("the saved message is back in the queue");
    assert_eq!(popped.body, "second draft");
    assert_eq!(popped.subject.as_deref(), Some("new subject"));
    assert!(
        !store
            .writer
            .finish_message_edit(b.0, b.1, id, None)
            .await
            .unwrap(),
        "a message that is no longer held cannot be saved again"
    );
}

/// Releasing an edit without changes puts the message back unchanged and in its
/// original place in the queue.
#[tokio::test]
async fn releasing_an_edit_keeps_the_text_and_the_queue_order() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let first = store
        .writer
        .insert_message(sanitized(message(a, b, "one")))
        .await
        .unwrap();
    store
        .writer
        .insert_message(sanitized(message(a, b, "two")))
        .await
        .unwrap();
    let before = store
        .reader
        .message_in_mailbox(b.0, b.1, first)
        .await
        .unwrap()
        .unwrap();

    store
        .writer
        .begin_message_edit(b.0, b.1, first)
        .await
        .unwrap()
        .unwrap();
    assert!(
        store
            .writer
            .finish_message_edit(b.0, b.1, first, None)
            .await
            .unwrap()
    );
    let after = store
        .reader
        .message_in_mailbox(b.0, b.1, first)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.state, MessageState::Pending);
    assert_eq!(after.body, before.body);
    assert_eq!(after.created_at, before.created_at);

    let popped = store
        .writer
        .pop_message(claim(b), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(popped.body, "one", "the released message is still first");
}

/// Only a pending message can be held: collected and cancelled mail is final.
#[tokio::test]
async fn collected_or_cancelled_mail_cannot_be_taken_for_editing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let collected = store
        .writer
        .insert_message(sanitized(message(a, b, "collected")))
        .await
        .unwrap();
    store
        .writer
        .pop_message(claim(b), Some(collected))
        .await
        .unwrap()
        .unwrap();
    let cancelled = store
        .writer
        .insert_message(sanitized(message(a, b, "cancelled")))
        .await
        .unwrap();
    store
        .writer
        .cancel_messages(a.0, a.1, Some(cancelled))
        .await
        .unwrap();

    for id in [collected, cancelled] {
        assert!(
            store
                .writer
                .begin_message_edit(b.0, b.1, id)
                .await
                .unwrap()
                .is_none()
        );
    }
}

/// A message whose body is within the published 8 000-character budget must
/// survive the store boundary whole, on both the insert and the edit-save
/// paths. The store field cap used to reuse the 16 KiB handoff budget, which
/// silently truncated multibyte bodies well inside that character budget
/// (#2241); the dedicated 32 KiB message cap holds 8 000 characters even at
/// UTF-8's four-byte worst case.
#[tokio::test]
async fn a_message_within_the_character_budget_is_not_truncated() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;

    // 6 000 three-byte characters plus a tail sentinel: 18 015 bytes, over the
    // old 16 KiB cap that would have cut the sentinel off.
    let three_byte = format!("{}{}", "界".repeat(6000), " FINAL-SENTINEL");
    assert_eq!(three_byte.chars().count(), 6015);
    assert!(three_byte.len() > 16 * 1024 && three_byte.len() < 32 * 1024);

    // insert_message path.
    let id = store
        .writer
        .insert_message(sanitized(message(a, b, &three_byte)))
        .await
        .unwrap();
    let popped = store
        .writer
        .pop_message(claim(b), Some(id))
        .await
        .unwrap()
        .expect("the message is in the inbox");
    assert_eq!(
        popped.body, three_byte,
        "insert_message must not truncate a body inside the character budget"
    );

    // finish_message_edit path, worst case: 8 000 four-byte characters =
    // 32 000 bytes, the largest a body within the 8 000-character budget can
    // be, still under the 32 KiB cap.
    let four_byte = "𝐀".repeat(8000);
    assert_eq!(four_byte.chars().count(), 8000);
    assert_eq!(four_byte.len(), 32_000);

    let edit_id = store
        .writer
        .insert_message(sanitized(message(a, b, "placeholder")))
        .await
        .unwrap();
    store
        .writer
        .begin_message_edit(b.0, b.1, edit_id)
        .await
        .unwrap()
        .expect("a pending message can be held");
    assert!(
        store
            .writer
            .finish_message_edit(
                b.0,
                b.1,
                edit_id,
                Some(sanitized(ai_memory_core::MessageEdit {
                    subject: None,
                    body: four_byte.clone(),
                })),
            )
            .await
            .unwrap()
    );
    let edited = store
        .writer
        .pop_message(claim(b), Some(edit_id))
        .await
        .unwrap()
        .expect("the saved message is back in the queue");
    assert_eq!(
        edited.body, four_byte,
        "finish_message_edit must not truncate a body inside the character budget"
    );
}

/// Evidence within the published 1 000-character budget (even at UTF-8's
/// four-byte worst case plus an MCP character-cap notice) must survive the
/// store boundary intact (#2283).
#[tokio::test]
async fn message_evidence_within_character_budget_is_not_truncated() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;

    // 500 three-byte characters plus a tail sentinel: 1 515 bytes, well over
    // the old 1 000-byte cap.
    let three_byte = format!("{} FINAL-SENTINEL", "界".repeat(500));
    assert_eq!(three_byte.chars().count(), 515);
    assert!(three_byte.len() > 1_000 && three_byte.len() < 4 * 1024);

    let mut first = message(a, b, "multibyte evidence");
    first.nature = MessageNature::Measured;
    first.evidence = Some(three_byte.clone());
    let first_id = store.writer.insert_message(sanitized(first)).await.unwrap();
    let first_popped = store
        .writer
        .pop_message(claim(b), Some(first_id))
        .await
        .unwrap()
        .expect("the first message is in the inbox");
    assert_eq!(first_popped.evidence.as_deref(), Some(three_byte.as_str()));

    // Worst case: 1 000 four-byte characters (4 000 bytes) plus an MCP
    // character-cap notice, still under the 4 KiB store cap.
    let four_byte_capped = format!(
        "{}\n[message evidence truncated; 500 chars omitted]",
        "𝐀".repeat(1_000)
    );
    assert!(four_byte_capped.len() > 4_000 && four_byte_capped.len() <= 4 * 1024);

    let mut second = message(a, b, "four-byte evidence");
    second.nature = MessageNature::Measured;
    second.evidence = Some(four_byte_capped.clone());
    let second_id = store
        .writer
        .insert_message(sanitized(second))
        .await
        .unwrap();
    let second_popped = store
        .writer
        .pop_message(claim(b), Some(second_id))
        .await
        .unwrap()
        .expect("the second message is in the inbox");
    assert_eq!(
        second_popped.evidence.as_deref(),
        Some(four_byte_capped.as_str())
    );
}

#[tokio::test]
async fn list_messages_after_pages_without_gaps_or_overlap() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;
    for i in 0..5 {
        store
            .writer
            .insert_message(sanitized(message(a, b, &format!("message {i}"))))
            .await
            .unwrap();
    }
    let all = store
        .reader
        .list_messages(b.0, b.1, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert_eq!(all.len(), 5);

    let mut paged = Vec::new();
    let mut after = None;
    loop {
        let page = store
            .reader
            .list_messages_after(b.0, b.1, MessageBox::Inbox, 2, after)
            .await
            .unwrap();
        if page.is_empty() {
            break;
        }
        assert!(page.len() <= 2, "the page ignored its limit");
        after = page.last().map(|m| m.id);
        paged.extend(page.into_iter().map(|m| m.id));
    }
    assert_eq!(
        paged,
        all.iter().map(|m| m.id).collect::<Vec<_>>(),
        "paging must cover the queue once, in order"
    );

    let unknown = ai_memory_core::MessageId::new();
    let empty = store
        .reader
        .list_messages_after(b.0, b.1, MessageBox::Inbox, 2, Some(unknown))
        .await
        .unwrap();
    assert!(
        empty.is_empty(),
        "an unknown cursor must not page another mailbox"
    );
}

/// The list hands out the ids `pop` and `cancel` consume, so the message a
/// cursor names can leave the queue before the next page. Its place in its own
/// mailbox still holds, while a cursor from another mailbox stays an empty page
/// whether that message is pending or consumed (#2356).
#[tokio::test]
async fn list_messages_after_keeps_its_place_once_the_cursor_is_consumed() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;
    let c = project(&store, "default", "project-c").await;
    // Sent first, so a cursor resolved outside B's mailbox would page all of it.
    let foreign = store
        .writer
        .insert_message(sanitized(message(a, c, "for project c")))
        .await
        .unwrap();
    for i in 0..5 {
        store
            .writer
            .insert_message(sanitized(message(a, b, &format!("message {i}"))))
            .await
            .unwrap();
    }
    let all: Vec<_> = store
        .reader
        .list_messages(b.0, b.1, MessageBox::Inbox, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(all.len(), 5);

    // Inbox: the recipient pops the last message of the first page by id.
    let first = store
        .reader
        .list_messages_after(b.0, b.1, MessageBox::Inbox, 2, None)
        .await
        .unwrap();
    let cursor = first.last().map(|m| m.id).unwrap();
    assert_eq!(cursor, all[1]);
    store
        .writer
        .pop_message(claim(b), Some(cursor))
        .await
        .unwrap()
        .expect("the cursor's message is popped");
    let next: Vec<_> = store
        .reader
        .list_messages_after(b.0, b.1, MessageBox::Inbox, 2, Some(cursor))
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(
        next,
        all[2..4].to_vec(),
        "a popped cursor must not end the paging"
    );

    // Outbox: the sender cancels the message its cursor names.
    let cancelled = store
        .writer
        .cancel_messages(a.0, a.1, Some(all[3]))
        .await
        .unwrap();
    assert_eq!(cancelled, 1);
    let rest: Vec<_> = store
        .reader
        .list_messages_after(a.0, a.1, MessageBox::Outbox, 2, Some(all[3]))
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(
        rest,
        vec![all[4]],
        "a cancelled cursor must not end the paging"
    );

    // A cursor from C's inbox never pages B's, pending or consumed.
    let page = store
        .reader
        .list_messages_after(b.0, b.1, MessageBox::Inbox, 50, Some(foreign))
        .await
        .unwrap();
    assert!(
        page.is_empty(),
        "a pending foreign cursor must not page B's inbox"
    );
    store
        .writer
        .pop_message(claim(c), Some(foreign))
        .await
        .unwrap()
        .expect("project c pops its own message");
    let page = store
        .reader
        .list_messages_after(b.0, b.1, MessageBox::Inbox, 50, Some(foreign))
        .await
        .unwrap();
    assert!(
        page.is_empty(),
        "a consumed foreign cursor must not page B's inbox"
    );
}

fn now_us() -> i64 {
    jiff::Timestamp::now().as_microsecond()
}

/// Wait until the clock has moved past `at`, so timestamps taken before and
/// after this call can never collide.
async fn after(at: i64) {
    while now_us() <= at {
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
}

async fn exists(
    store: &Store,
    to: (WorkspaceId, ProjectId),
    id: ai_memory_core::MessageId,
) -> bool {
    store
        .reader
        .message_in_mailbox(to.0, to.1, id)
        .await
        .unwrap()
        .is_some()
}

/// `message purge` deletes only finished mail (#2694): claimed and cancelled
/// messages go, pending and editing ones stay whatever their age.
#[tokio::test]
async fn purge_removes_only_claimed_and_cancelled_messages() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let insert = |body: &'static str| store.writer.insert_message(sanitized(message(a, b, body)));

    let claimed = insert("claimed").await.unwrap();
    store
        .writer
        .pop_message(claim(b), Some(claimed))
        .await
        .unwrap()
        .unwrap();
    let cancelled = insert("cancelled").await.unwrap();
    store
        .writer
        .cancel_messages(a.0, a.1, Some(cancelled))
        .await
        .unwrap();
    let editing = insert("editing").await.unwrap();
    store
        .writer
        .begin_message_edit(b.0, b.1, editing)
        .await
        .unwrap()
        .unwrap();
    let pending = insert("pending").await.unwrap();

    let cutoff = now_us();
    after(cutoff).await;
    let summary = store
        .writer
        .purge_finished_messages(MessagePurgeScope::All, cutoff + 1, PurgeMode::Commit)
        .await
        .unwrap();

    assert_eq!(summary.removed, 2);
    assert!(!exists(&store, b, claimed).await);
    assert!(!exists(&store, b, cancelled).await);
    assert!(
        exists(&store, b, editing).await,
        "an edit in progress stays"
    );
    assert!(exists(&store, b, pending).await, "undelivered mail stays");
}

/// A cancelled message ages from its cancellation, not its creation: mail sent
/// long ago but cancelled a moment ago is not old enough to purge.
#[tokio::test]
async fn purge_ages_a_cancelled_message_from_its_cancellation() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let id = store
        .writer
        .insert_message(sanitized(message(a, b, "sent early, cancelled late")))
        .await
        .unwrap();
    let cutoff = now_us();
    after(cutoff).await;
    store
        .writer
        .cancel_messages(a.0, a.1, Some(id))
        .await
        .unwrap();

    let summary = store
        .writer
        .purge_finished_messages(MessagePurgeScope::All, cutoff, PurgeMode::Commit)
        .await
        .unwrap();

    assert_eq!(summary.removed, 0);
    assert!(exists(&store, b, id).await);
}

/// A preview deletes nothing and names every project the purge would touch,
/// with how many messages each keeps: zero means the purge takes the project's
/// last message.
#[tokio::test]
async fn purge_preview_reports_each_project_and_deletes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let c = project(&store, "team", "other").await;
    let finished = store
        .writer
        .insert_message(sanitized(message(a, b, "done")))
        .await
        .unwrap();
    store
        .writer
        .pop_message(claim(b), Some(finished))
        .await
        .unwrap()
        .unwrap();
    store
        .writer
        .insert_message(sanitized(message(a, c, "still waiting")))
        .await
        .unwrap();
    let cutoff = now_us();
    after(cutoff).await;

    let preview = store
        .writer
        .purge_finished_messages(MessagePurgeScope::All, cutoff + 1, PurgeMode::Preview)
        .await
        .unwrap();

    assert_eq!(preview.removed, 1);
    assert_eq!(
        preview
            .projects
            .iter()
            .map(|p| (p.project.as_str(), p.removed, p.remaining))
            .collect::<Vec<_>>(),
        [("receiver", 1, 0), ("sender", 1, 1)]
    );
    assert!(
        exists(&store, b, finished).await,
        "a preview deletes nothing"
    );
}

/// A project-scoped purge only takes mail sent from or to that project.
#[tokio::test]
async fn purge_scoped_to_a_project_leaves_other_projects_mail() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "a").await;
    let b = project(&store, "team", "b").await;
    let c = project(&store, "team", "c").await;
    let d = project(&store, "other", "d").await;
    let mut ids = Vec::new();
    for (from, to) in [(a, b), (c, a), (c, d)] {
        let id = store
            .writer
            .insert_message(sanitized(message(from, to, "done")))
            .await
            .unwrap();
        store
            .writer
            .pop_message(claim(to), Some(id))
            .await
            .unwrap()
            .unwrap();
        ids.push((to, id));
    }
    let cutoff = now_us();
    after(cutoff).await;

    let summary = store
        .writer
        .purge_finished_messages(
            MessagePurgeScope::Project(a.0, a.1),
            cutoff + 1,
            PurgeMode::Commit,
        )
        .await
        .unwrap();

    assert_eq!(summary.removed, 2);
    assert!(!exists(&store, ids[0].0, ids[0].1).await, "sent by a");
    assert!(!exists(&store, ids[1].0, ids[1].1).await, "sent to a");
    assert!(
        exists(&store, ids[2].0, ids[2].1).await,
        "c to d is not a's mail"
    );

    let workspace = store
        .writer
        .purge_finished_messages(
            MessagePurgeScope::Workspace(a.0),
            cutoff + 1,
            PurgeMode::Preview,
        )
        .await
        .unwrap();
    assert_eq!(
        workspace.removed, 1,
        "c to d crosses into the team workspace"
    );
}

/// Move a message's expiry into the past, as time passing would.
fn expire_now(store: &Store, id: ai_memory_core::MessageId) {
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "UPDATE agent_messages SET expires_at = ?1 WHERE id = ?2",
            rusqlite::params![jiff::Timestamp::now().as_microsecond() - 1, id.as_bytes()],
        )
        .unwrap();
}

fn in_an_hour() -> Option<jiff::Timestamp> {
    Some(jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1))
}

/// Expired mail (#2857) leaves every delivery path at once: both mailbox
/// listings, the briefing and notice counts, the queue pop and the pop by id,
/// which says why. Mail that has not expired yet, and mail without an expiry,
/// is delivered as before.
#[tokio::test]
async fn expired_mail_is_hidden_counted_out_and_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let mut stale = message(a, b, "main moved to abc123");
    stale.expires_at = in_an_hour();
    let stale = store.writer.insert_message(sanitized(stale)).await.unwrap();
    let mut fresh = message(a, b, "server upgraded");
    fresh.expires_at = in_an_hour();
    let fresh = store.writer.insert_message(sanitized(fresh)).await.unwrap();
    let forever = store
        .writer
        .insert_message(sanitized(message(a, b, "no expiry")))
        .await
        .unwrap();

    let listed = store
        .reader
        .list_messages(b.0, b.1, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert_eq!(listed.len(), 3, "nothing has expired yet");
    assert!(listed[0].expires_at.is_some());
    assert_eq!(listed[2].expires_at, None);

    expire_now(&store, stale);
    for mailbox in [MessageBox::Inbox, MessageBox::Outbox] {
        let (ws, proj) = if matches!(mailbox, MessageBox::Inbox) {
            b
        } else {
            a
        };
        let ids: Vec<_> = store
            .reader
            .list_messages(ws, proj, mailbox, 50)
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, [fresh, forever], "{mailbox:?} hides expired mail");
    }
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        2
    );
    assert_eq!(
        store
            .reader
            .pending_messages_for_agent(b.0, b.1, AgentKind::Other, None)
            .await
            .unwrap(),
        2
    );

    let error = store
        .writer
        .pop_message(claim(b), Some(stale))
        .await
        .expect_err("an expired message cannot be popped by id");
    assert!(error.to_string().contains("message_expired"), "{error}");
    let popped = store
        .writer
        .pop_message(claim(b), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(popped.id, fresh, "the queue pop skips expired mail");
}

/// The expired-by-id reason is given only to a claimant that could otherwise
/// have taken the message, so it reveals nothing about mail addressed to a
/// different harness: that caller gets the same empty result as before.
#[tokio::test]
async fn expired_mail_for_another_harness_pops_as_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let mut directed = message(a, b, "codex only");
    directed.to_agent = Some(AgentKind::Codex);
    directed.expires_at = in_an_hour();
    let id = store
        .writer
        .insert_message(sanitized(directed))
        .await
        .unwrap();
    expire_now(&store, id);

    let mut other = claim(b);
    other.claiming_agent = AgentKind::ClaudeCode;
    assert!(
        store
            .writer
            .pop_message(other, Some(id))
            .await
            .unwrap()
            .is_none()
    );
    let mut codex = claim(b);
    codex.claiming_agent = AgentKind::Codex;
    let error = store
        .writer
        .pop_message(codex, Some(id))
        .await
        .expect_err("its own harness is told it expired");
    assert!(error.to_string().contains("message_expired"), "{error}");
}

/// The store refuses an expiry that is already past, the last gate behind the
/// tool-level validation (#2857).
#[tokio::test]
async fn a_past_expiry_is_refused_at_the_store_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let mut late = message(a, b, "too late");
    late.expires_at = Some(jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1));
    let error = store
        .writer
        .insert_message(sanitized(late))
        .await
        .expect_err("a past expiry is refused");
    assert!(error.to_string().contains("expires_at"), "{error}");
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        0
    );
}

/// Expired mail waiting for the sweep does not hold a slot in the bounded
/// inbox, so a full inbox of stale notices cannot block new mail.
#[tokio::test]
async fn expired_mail_does_not_fill_the_inbox() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    for i in 0..MAX_PENDING_INBOX_MESSAGES {
        let mut m = message(a, b, &format!("notice {i}"));
        m.expires_at = in_an_hour();
        store.writer.insert_message(sanitized(m)).await.unwrap();
    }
    assert!(
        store
            .writer
            .insert_message(sanitized(message(a, b, "one too many")))
            .await
            .is_err(),
        "control: a full inbox refuses"
    );
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "UPDATE agent_messages SET expires_at = ?1",
            [jiff::Timestamp::now().as_microsecond() - 1],
        )
        .unwrap();
    store
        .writer
        .insert_message(sanitized(message(a, b, "fits again")))
        .await
        .expect("expired mail frees its slot");
}

/// An expired message is absent from the sender's outbox. Cancelling by
/// ID or clearing the outbox must leave it for the recipient's sweep.
#[tokio::test]
async fn cancel_skips_expired_mail_before_the_forget_sweep() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let send = |mut m: NewAgentMessage| {
        m.expires_at = in_an_hour();
        store.writer.insert_message(sanitized(m))
    };
    let stale = send(message(a, b, "stale")).await.unwrap();
    let notice = send(broadcast(a, b, "old notice")).await.unwrap();
    let live = send(message(a, b, "still pending")).await.unwrap();
    expire_now(&store, stale);
    expire_now(&store, notice);

    let cancel = |id| store.writer.cancel_messages(a.0, a.1, id);
    assert_eq!(cancel(Some(stale)).await.unwrap(), 0);
    assert_eq!(cancel(None).await.unwrap(), 1);
    expire_now(&store, live);
    for mode in [PurgeMode::Preview, PurgeMode::Commit] {
        let count = store
            .writer
            .purge_expired_messages(b.0, b.1, now_us(), mode)
            .await
            .unwrap();
        assert_eq!(count, 2, "mail cancelled before expiry remains history");
    }
}

/// An edit begun after expiry would move the message out of reach of
/// the forget sweep. A hold taken before expiry still belongs to its editor.
#[tokio::test]
async fn expired_mail_cannot_be_taken_for_editing_before_the_forget_sweep() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let send = |body| {
        let mut m = message(a, b, body);
        m.expires_at = in_an_hour();
        store.writer.insert_message(sanitized(m))
    };
    let stale = send("stale").await.unwrap();
    let held = send("already held").await.unwrap();
    let edit = |id| store.writer.begin_message_edit(b.0, b.1, id);
    assert!(edit(held).await.unwrap().is_some());
    expire_now(&store, stale);
    expire_now(&store, held);

    assert!(edit(stale).await.unwrap().is_none());
    for mode in [PurgeMode::Preview, PurgeMode::Commit] {
        let removed = store
            .writer
            .purge_expired_messages(b.0, b.1, now_us(), mode)
            .await
            .unwrap();
        assert_eq!(removed, 1);
    }
    assert!(
        store
            .writer
            .finish_message_edit(b.0, b.1, held, None)
            .await
            .unwrap()
    );
}

/// The forget sweep's message pass deletes only this inbox's expired pending
/// mail (#2857): a preview counts without deleting, a claimed message past
/// its expiry is history and stays, and another project's expired mail is
/// left to that project's own sweep.
#[tokio::test]
async fn purge_expired_messages_deletes_only_this_inboxs_expired_pending_mail() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let c = project(&store, "team", "bystander").await;
    let send = |to, body: &'static str| {
        let mut m = message(a, to, body);
        m.expires_at = in_an_hour();
        store.writer.insert_message(sanitized(m))
    };
    let expired = send(b, "stale").await.unwrap();
    let live = send(b, "live").await.unwrap();
    let claimed = send(b, "claimed").await.unwrap();
    let foreign = send(c, "other inbox").await.unwrap();
    store
        .writer
        .pop_message(claim(b), Some(claimed))
        .await
        .unwrap()
        .unwrap();
    for id in [expired, claimed, foreign] {
        expire_now(&store, id);
    }
    let now = jiff::Timestamp::now().as_microsecond();
    let preview = store
        .writer
        .purge_expired_messages(b.0, b.1, now, PurgeMode::Preview)
        .await
        .unwrap();
    assert_eq!(preview, 1);
    let removed = store
        .writer
        .purge_expired_messages(b.0, b.1, now, PurgeMode::Commit)
        .await
        .unwrap();
    assert_eq!(removed, 1);
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    for (id, kept) in [
        (expired, false),
        (live, true),
        (claimed, true),
        (foreign, true),
    ] {
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM agent_messages WHERE id = ?1",
                [id.as_bytes()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(n == 1, kept, "{id}");
    }
}

/// One project's inbox with mail for every kind of address: shared, each of
/// two harnesses, each of two Codex sessions, and an expired shared notice.
/// Returns the store, the recipient and the sessions `(codex a, codex b,
/// claude)`.
async fn addressed_inbox() -> (
    tempfile::TempDir,
    Store,
    (WorkspaceId, ProjectId),
    [SessionId; 3],
) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let codex_a = session(&store, b, AgentKind::Codex).await;
    let codex_b = session(&store, b, AgentKind::Codex).await;
    let claude = session(&store, b, AgentKind::ClaudeCode).await;
    let addresses: [(Option<AgentKind>, Option<SessionId>, bool); 6] = [
        (None, None, false),
        (Some(AgentKind::Codex), None, false),
        (Some(AgentKind::ClaudeCode), None, false),
        (Some(AgentKind::Codex), Some(codex_a), false),
        (None, Some(codex_b), false),
        (None, None, true),
    ];
    for (i, (to_agent, to_session, expired)) in addresses.into_iter().enumerate() {
        let mut m = message(a, b, &format!("mail {i}"));
        m.to_agent = to_agent;
        m.to_session = to_session;
        m.expires_at = Some(jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1));
        let id = store.writer.insert_message(sanitized(m)).await.unwrap();
        if expired {
            expire_now(&store, id);
        }
    }
    (tmp, store, b, [codex_a, codex_b, claude])
}

/// `list_claimable_messages` returns exactly the mail the pop accepts from
/// the same claimant (#2856), for every combination of harness and session
/// several sessions of one project can present (invariant #16). Each
/// claimant gets a fresh inbox: its claimable listing must equal the set of
/// ids a pop by id hands it, in queue order, and be a subset of the plain
/// listing.
#[tokio::test]
async fn the_claimable_listing_is_exactly_what_pop_accepts() {
    for claimant in 0..6 {
        let (_tmp, store, b, [codex_a, codex_b, claude]) = addressed_inbox().await;
        let (agent, session) = [
            (AgentKind::Codex, Some(codex_a)),
            (AgentKind::Codex, Some(codex_b)),
            (AgentKind::Codex, None),
            (AgentKind::ClaudeCode, Some(claude)),
            (AgentKind::ClaudeCode, None),
            (AgentKind::Other, None),
        ][claimant];
        let mut c = claim(b);
        c.claiming_agent = agent;
        c.claiming_session = session;
        let listed: Vec<_> = store
            .reader
            .list_claimable_messages(c.clone(), 50, None)
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        let all: Vec<_> = store
            .reader
            .list_messages(b.0, b.1, MessageBox::Inbox, 50)
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert!(listed.iter().all(|id| all.contains(id)), "{claimant}");
        let mut accepted = Vec::new();
        for id in &all {
            if let Ok(Some(m)) = store.writer.pop_message(c.clone(), Some(*id)).await {
                accepted.push(m.id);
            }
        }
        // The expired notice is not in `all`; pop refuses it by id as well.
        assert_eq!(
            listed, accepted,
            "claimant {claimant}: {agent:?} {session:?}"
        );
        assert!(
            !listed.is_empty(),
            "every claimant can take the shared mail"
        );
    }
}

/// The claimable view of each sibling session leaves out mail addressed to
/// the other one and to the other harness, and honours the `after` cursor.
#[tokio::test]
async fn sibling_sessions_see_only_their_own_claimable_mail() {
    let (_tmp, store, b, [codex_a, codex_b, _claude]) = addressed_inbox().await;
    let view = |session| {
        let mut c = claim(b);
        c.claiming_agent = AgentKind::Codex;
        c.claiming_session = Some(session);
        let store = &store;
        async move {
            store
                .reader
                .list_claimable_messages(c, 50, None)
                .await
                .unwrap()
                .into_iter()
                .map(|m| m.body)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(view(codex_a).await, ["mail 0", "mail 1", "mail 3"]);
    assert_eq!(view(codex_b).await, ["mail 0", "mail 1", "mail 4"]);
    let mut c = claim(b);
    c.claiming_agent = AgentKind::Codex;
    c.claiming_session = Some(codex_a);
    let first = store
        .reader
        .list_claimable_messages(c.clone(), 1, None)
        .await
        .unwrap();
    let rest: Vec<_> = store
        .reader
        .list_claimable_messages(c, 50, Some(first[0].id))
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.body)
        .collect();
    assert_eq!(rest, ["mail 1", "mail 3"]);
}

fn as_session(to: (WorkspaceId, ProjectId), agent: AgentKind, session: SessionId) -> MessageClaim {
    MessageClaim {
        claiming_agent: agent,
        claiming_session: Some(session),
        claiming_environment: None,
        ..claim(to)
    }
}

fn broadcast(
    from: (WorkspaceId, ProjectId),
    to: (WorkspaceId, ProjectId),
    body: &str,
) -> NewAgentMessage {
    NewAgentMessage {
        broadcast: true,
        ..message(from, to, body)
    }
}

fn receipts(store: &Store, id: ai_memory_core::MessageId) -> i64 {
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM agent_message_receipts WHERE message_id = ?1",
            [id.as_bytes()],
            |row| row.get(0),
        )
        .unwrap()
}

/// Broadcast mail (#2855) reaches every session of the recipient project
/// once (invariant #16): each of three sessions, two of them the same
/// harness, pops it by queue; none pops it twice, by queue or by id; a claim
/// without a session gets nothing; the message stays pending for the others,
/// and each session's listing and session-start notice count say whether it
/// already claimed it.
#[tokio::test]
async fn broadcast_mail_reaches_every_session_once() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let sessions = [
        (AgentKind::Codex, session(&store, b, AgentKind::Codex).await),
        (AgentKind::Codex, session(&store, b, AgentKind::Codex).await),
        (
            AgentKind::ClaudeCode,
            session(&store, b, AgentKind::ClaudeCode).await,
        ),
    ];
    let id = store
        .writer
        .insert_message(sanitized(broadcast(a, b, "the API moved to v2")))
        .await
        .unwrap();

    assert!(
        store
            .writer
            .pop_message(claim(b), Some(id))
            .await
            .unwrap()
            .is_none(),
        "a claim without a session has no receipt to record"
    );
    for (n, (agent, session)) in sessions.into_iter().enumerate() {
        let me = as_session(b, agent, session);
        let listed = store
            .reader
            .list_inbox_as(b.0, b.1, 50, None, session)
            .await
            .unwrap();
        assert_eq!(listed[0].claimed_by_caller, Some(false));
        let notice = || {
            store
                .reader
                .pending_messages_for_agent(b.0, b.1, agent, Some(session))
        };
        assert_eq!(notice().await.unwrap(), 1);
        let popped = store
            .writer
            .pop_message(me.clone(), None)
            .await
            .unwrap()
            .expect("each session claims the broadcast once");
        assert_eq!(popped.id, id);
        assert!(popped.broadcast);
        assert_eq!(popped.claimed_by_caller, Some(true));
        assert!(
            store
                .writer
                .pop_message(me.clone(), None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .writer
                .pop_message(me.clone(), Some(id))
                .await
                .unwrap()
                .is_none(),
            "a second claim by id is refused too"
        );
        assert!(
            store
                .reader
                .list_claimable_messages(me, 50, None)
                .await
                .unwrap()
                .is_empty()
        );
        let listed = store
            .reader
            .list_inbox_as(b.0, b.1, 50, None, session)
            .await
            .unwrap();
        assert_eq!(listed[0].claimed_by_caller, Some(true));
        assert_eq!(
            notice().await.unwrap(),
            0,
            "the notice drops a claimed broadcast"
        );
        assert_eq!(receipts(&store, id), n as i64 + 1);
    }
    let plain = store
        .reader
        .list_messages(b.0, b.1, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert_eq!(plain.len(), 1, "a broadcast stays pending after claims");
    assert!(plain[0].broadcast);
    assert_eq!(plain[0].state, MessageState::Pending);
    assert_eq!(plain[0].claimed_by_caller, None);

    // Claim-once mail in the same inbox keeps its single delivery.
    let once = store
        .writer
        .insert_message(sanitized(message(a, b, "claim once")))
        .await
        .unwrap();
    let first = as_session(b, sessions[0].0, sessions[0].1);
    let second = as_session(b, sessions[1].0, sessions[1].1);
    assert_eq!(
        store
            .writer
            .pop_message(first, None)
            .await
            .unwrap()
            .unwrap()
            .id,
        once
    );
    assert!(
        store
            .writer
            .pop_message(second, None)
            .await
            .unwrap()
            .is_none()
    );
}

/// Concurrent pops by the same session record one claim (#2855): the
/// (message, session) key turns the loser into a no-op, by id and by queue,
/// while a sibling session racing alongside still gets its own copy.
#[tokio::test]
async fn concurrent_pops_by_one_session_claim_a_broadcast_once() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let one = as_session(
        b,
        AgentKind::Codex,
        session(&store, b, AgentKind::Codex).await,
    );
    let other = as_session(
        b,
        AgentKind::Codex,
        session(&store, b, AgentKind::Codex).await,
    );
    for by_id in [true, false] {
        let id = store
            .writer
            .insert_message(sanitized(broadcast(a, b, "race")))
            .await
            .unwrap();
        let target = by_id.then_some(id);
        let (r1, r2, r3) = tokio::join!(
            store.writer.pop_message(one.clone(), target),
            store.writer.pop_message(one.clone(), target),
            store.writer.pop_message(other.clone(), target),
        );
        let mine = [r1.unwrap(), r2.unwrap()]
            .into_iter()
            .flatten()
            .filter(|m| m.id == id)
            .count();
        assert_eq!(
            mine, 1,
            "one session claims a broadcast once (by_id={by_id})"
        );
        assert_eq!(r3.unwrap().map(|m| m.id), Some(id));
        assert_eq!(receipts(&store, id), 2);
        store
            .writer
            .cancel_messages(a.0, a.1, Some(id))
            .await
            .unwrap();
    }
}

/// `to_agent` narrows a broadcast to one harness's sessions; `to_session`
/// cannot be combined with it, at the store boundary too (#2855).
#[tokio::test]
async fn a_broadcast_can_name_a_harness_but_not_a_session() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let codex = session(&store, b, AgentKind::Codex).await;
    let claude = session(&store, b, AgentKind::ClaudeCode).await;

    let mut one_session = broadcast(a, b, "nope");
    one_session.to_session = Some(codex);
    let error = store
        .writer
        .insert_message(sanitized(one_session))
        .await
        .expect_err("a broadcast for one session is a contradiction");
    assert!(error.to_string().contains("broadcast"), "{error}");

    let mut codex_only = broadcast(a, b, "codex sessions only");
    codex_only.to_agent = Some(AgentKind::Codex);
    let id = store
        .writer
        .insert_message(sanitized(codex_only))
        .await
        .unwrap();
    assert!(
        store
            .writer
            .pop_message(as_session(b, AgentKind::ClaudeCode, claude), Some(id))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .writer
            .pop_message(as_session(b, AgentKind::Codex, codex), Some(id))
            .await
            .unwrap()
            .is_some()
    );
}

/// The sender's cancel and the expiry end a broadcast for every session at
/// once, including those that have not claimed it yet, and deleting the
/// message (finished-mail purge, forget sweep) takes its receipts with it
/// (#2855).
#[tokio::test]
async fn cancel_and_expiry_end_a_broadcast_for_everyone_and_purges_drop_receipts() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let early = as_session(
        b,
        AgentKind::Codex,
        session(&store, b, AgentKind::Codex).await,
    );
    let late = as_session(
        b,
        AgentKind::Codex,
        session(&store, b, AgentKind::Codex).await,
    );

    let cancelled = store
        .writer
        .insert_message(sanitized(broadcast(a, b, "retracted")))
        .await
        .unwrap();
    let mut expiring = broadcast(a, b, "stale soon");
    expiring.expires_at = in_an_hour();
    let expiring = store
        .writer
        .insert_message(sanitized(expiring))
        .await
        .unwrap();
    for id in [cancelled, expiring] {
        store
            .writer
            .pop_message(early.clone(), Some(id))
            .await
            .unwrap()
            .unwrap();
        assert!(
            store
                .reader
                .message_claim_receipt(early.clone(), id)
                .await
                .unwrap()
                .is_some()
        );
    }
    store
        .writer
        .cancel_messages(a.0, a.1, Some(cancelled))
        .await
        .unwrap();
    expire_now(&store, expiring);

    // The receipts still exist until purge, but neither broadcast is live.
    for id in [cancelled, expiring] {
        assert_eq!(receipts(&store, id), 1);
        assert_eq!(
            store
                .reader
                .message_claim_receipt(early.clone(), id)
                .await
                .unwrap(),
            None
        );
    }

    assert!(
        store
            .writer
            .pop_message(late.clone(), Some(cancelled))
            .await
            .unwrap()
            .is_none(),
        "a cancelled broadcast is gone for the sessions that never claimed it"
    );
    let error = store
        .writer
        .pop_message(late.clone(), Some(expiring))
        .await
        .expect_err("an expired broadcast says why");
    assert!(error.to_string().contains("message_expired"), "{error}");
    assert!(
        store
            .reader
            .list_claimable_messages(late, 50, None)
            .await
            .unwrap()
            .is_empty()
    );

    let cutoff = now_us();
    after(cutoff).await;
    store
        .writer
        .purge_finished_messages(MessagePurgeScope::All, cutoff + 1, PurgeMode::Commit)
        .await
        .unwrap();
    assert!(!exists(&store, b, cancelled).await);
    assert_eq!(receipts(&store, cancelled), 0);
    assert_eq!(receipts(&store, expiring), 1);
    store
        .writer
        .purge_expired_messages(b.0, b.1, now_us(), PurgeMode::Commit)
        .await
        .unwrap();
    assert!(!exists(&store, b, expiring).await);
    assert_eq!(receipts(&store, expiring), 0);
}

/// Receipts follow their message and their session through project
/// lifecycle operations (#2855): a merged project's broadcast keeps its
/// receipts, so a session that claimed it before the merge cannot claim it
/// again; purging a session drops only that session's receipt; purging the
/// recipient project drops the rest, with no orphan rows.
#[tokio::test]
async fn broadcast_receipts_survive_a_merge_and_leave_with_a_purge() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let src = project(&store, "team", "old-name").await;
    let dst = project(&store, "team", "new-name").await;
    let claimed = session(&store, src, AgentKind::Codex).await;
    let purged = session(&store, src, AgentKind::Codex).await;
    let id = store
        .writer
        .insert_message(sanitized(broadcast(a, src, "for everyone")))
        .await
        .unwrap();
    for session in [claimed, purged] {
        store
            .writer
            .pop_message(as_session(src, AgentKind::Codex, session), Some(id))
            .await
            .unwrap()
            .unwrap();
        store.writer.end_session(session, None).await.unwrap();
    }
    store
        .writer
        .merge_project(src.0, src.1, dst.1, Vec::new(), true)
        .await
        .unwrap();
    assert_eq!(receipts(&store, id), 2, "a merge carries the receipts");
    assert!(
        store
            .writer
            .pop_message(as_session(dst, AgentKind::Codex, claimed), Some(id))
            .await
            .unwrap()
            .is_none(),
        "a session that claimed before the merge cannot claim again"
    );
    let newcomer = session(&store, dst, AgentKind::Codex).await;
    assert!(
        store
            .writer
            .pop_message(as_session(dst, AgentKind::Codex, newcomer), Some(id))
            .await
            .unwrap()
            .is_some()
    );

    store
        .writer
        .purge_session(
            dst.0,
            dst.1,
            purged,
            None,
            ai_memory_store::Compaction::Skip,
            PurgeMode::Commit,
        )
        .await
        .unwrap();
    assert_eq!(
        receipts(&store, id),
        2,
        "only the purged session's receipt left"
    );
    store
        .writer
        .purge_project(
            dst.0,
            dst.1,
            "team/new-name",
            None,
            true,
            ai_memory_store::Compaction::Skip,
            PurgeMode::Commit,
        )
        .await
        .unwrap();
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    let orphans: i64 = conn
        .query_row("SELECT COUNT(*) FROM agent_message_receipts", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(orphans, 0);
    let violations: i64 = conn
        .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(violations, 0);
}

/// A session of another project cannot claim a broadcast or see it in its
/// own inbox (#2855): the receipt is recorded only through a claim scoped to
/// the recipient coordinate.
#[tokio::test]
async fn another_projects_session_cannot_list_or_claim_a_broadcast() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let c = project(&store, "team", "bystander").await;
    let outsider = session(&store, c, AgentKind::Codex).await;
    let id = store
        .writer
        .insert_message(sanitized(broadcast(a, b, "for b only")))
        .await
        .unwrap();
    let theirs = as_session(c, AgentKind::Codex, outsider);
    assert!(
        store
            .writer
            .pop_message(theirs.clone(), Some(id))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .reader
            .list_claimable_messages(theirs, 50, None)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .reader
            .list_inbox_as(c.0, c.1, 50, None, outsider)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(receipts(&store, id), 0);
    // Control: the recipient's own session claims it.
    let insider = session(&store, b, AgentKind::Codex).await;
    assert!(
        store
            .writer
            .pop_message(as_session(b, AgentKind::Codex, insider), Some(id))
            .await
            .unwrap()
            .is_some()
    );
}

/// A held message counts toward the inbox cap (#2884) only while it can still
/// be delivered: once its expiry (#2857) passes it frees the slot like any
/// expired mail, while an unexpired held message keeps holding it.
#[tokio::test]
async fn an_expired_held_message_frees_its_inbox_slot() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;

    let mut expiring = message(a, b, "held, then expired");
    expiring.expires_at = in_an_hour();
    let held = store
        .writer
        .insert_message(sanitized(expiring))
        .await
        .unwrap();
    for i in 1..MAX_PENDING_INBOX_MESSAGES {
        store
            .writer
            .insert_message(sanitized(message(a, b, &format!("msg {i}"))))
            .await
            .unwrap();
    }
    store
        .writer
        .begin_message_edit(b.0, b.1, held)
        .await
        .unwrap()
        .expect("a pending message can be held");
    let err = store
        .writer
        .insert_message(sanitized(message(a, b, "too early")))
        .await
        .expect_err("an unexpired held message keeps its slot");
    assert!(err.to_string().contains("full"), "{err}");

    expire_now(&store, held);
    store
        .writer
        .insert_message(sanitized(message(a, b, "into the freed slot")))
        .await
        .expect("an expired held message no longer counts toward the cap");
    let err = store
        .writer
        .insert_message(sanitized(message(a, b, "one more")))
        .await
        .expect_err("the freed slot is taken again");
    assert!(err.to_string().contains("full"), "{err}");
}

/// A session that lost a pop's response can check whether it won the claim
/// (#3012). Sessions A and B race for M; only A's receipt reads as a claim,
/// and every other case (the loser, a claim-once message still pending, a
/// lookup from another project, another operator borrowing A's session, a
/// claim with no session, a purged message) reads the same `None`. Lookups
/// never claim anything: N stays pending throughout.
#[tokio::test]
async fn only_the_claiming_session_and_operator_read_a_claim_receipt() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "default", "project-a").await;
    let b = project(&store, "default", "project-b").await;
    let session_a = session(&store, b, AgentKind::Codex).await;
    let session_b = session(&store, b, AgentKind::Codex).await;
    let m = store
        .writer
        .insert_message(sanitized(message(a, b, "M")))
        .await
        .unwrap();
    let n = store
        .writer
        .insert_message(sanitized(message(a, b, "N")))
        .await
        .unwrap();
    let alice = |session| MessageClaim {
        claiming_user: Some("user:alice".into()),
        ..as_session(b, AgentKind::Codex, session)
    };
    let (won, lost) = tokio::join!(
        store.writer.pop_message(alice(session_a), Some(m)),
        store.writer.pop_message(alice(session_b), Some(m)),
    );
    let (won, lost) = (won.unwrap(), lost.unwrap());
    assert!(won.is_some() && lost.is_none(), "A pops first in the queue");
    let claimed_at = won.unwrap().claimed_at.expect("claimed");

    let receipt = |c: MessageClaim, id| {
        let reader = store.reader.clone();
        async move { reader.message_claim_receipt(c, id).await.unwrap() }
    };
    for _ in 0..3 {
        assert_eq!(receipt(alice(session_a), m).await, Some(claimed_at));
    }
    // Same operator, the losing session: no receipt.
    assert_eq!(receipt(alice(session_b), m).await, None);
    // Pending mail has no receipt, and looking it up never claims it.
    assert_eq!(receipt(alice(session_a), n).await, None);
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        1
    );
    // Another operator naming A's session (visible to it: A records no
    // operator) does not inherit A's claim.
    let bob = MessageClaim {
        claiming_user: Some("user:bob".into()),
        ..as_session(b, AgentKind::Codex, session_a)
    };
    assert_eq!(receipt(bob, m).await, None);
    // A claim without a session proves nothing.
    let sessionless = MessageClaim {
        claiming_user: Some("user:alice".into()),
        ..claim(b)
    };
    assert_eq!(receipt(sessionless, m).await, None);
    // The id looked up in another inbox is foreign mail.
    let elsewhere = MessageClaim {
        workspace_id: a.0,
        project_id: a.1,
        ..alice(session_a)
    };
    assert_eq!(receipt(elsewhere, m).await, None);

    // Broadcast mail: the receipt is the claiming session's own.
    let all = store
        .writer
        .insert_message(sanitized(broadcast(a, b, "everyone")))
        .await
        .unwrap();
    store
        .writer
        .pop_message(alice(session_a), Some(all))
        .await
        .unwrap()
        .expect("A claims the broadcast once");
    assert!(receipt(alice(session_a), all).await.is_some());
    assert_eq!(receipt(alice(session_b), all).await, None);

    // Once purged, the claim is unknown.
    let cutoff = jiff::Timestamp::now().as_microsecond() + 1;
    store
        .writer
        .purge_finished_messages(MessagePurgeScope::All, cutoff, PurgeMode::Commit)
        .await
        .unwrap();
    assert_eq!(receipt(alice(session_a), m).await, None);
    assert_eq!(
        store.reader.pending_message_count(b.0, b.1).await.unwrap(),
        2
    );
}

fn label(raw: &str) -> ai_memory_core::EnvironmentLabel {
    ai_memory_core::EnvironmentLabel::parse(raw).unwrap()
}

fn in_environment(to: (WorkspaceId, ProjectId), environment: Option<&str>) -> MessageClaim {
    MessageClaim {
        claiming_environment: environment.map(label),
        ..claim(to)
    }
}

/// Mail addressed to an environment label (#3008) is claimed only by a
/// caller declaring that label: a claim that declares none or another label
/// gets nothing by queue or by id, and neither its claimable listing nor the
/// notice count offers the message. Controls: shared mail still reaches
/// those callers, the plain listing shows the address, and the declaring
/// caller claims it once.
#[tokio::test]
async fn environment_addressed_mail_is_claimed_only_by_a_caller_declaring_that_label() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let mut addressed = message(a, b, "for the laptop");
    addressed.to_environment = Some(label("laptop"));
    let id = store
        .writer
        .insert_message(sanitized(addressed))
        .await
        .unwrap();

    for wrong in [None, Some("desk"), Some("laptop2")] {
        let c = in_environment(b, wrong);
        assert!(
            store
                .writer
                .pop_message(c.clone(), Some(id))
                .await
                .unwrap()
                .is_none(),
            "{wrong:?} popped laptop mail by id"
        );
        assert!(
            store
                .writer
                .pop_message(c.clone(), None)
                .await
                .unwrap()
                .is_none(),
            "{wrong:?} popped laptop mail by queue"
        );
        assert!(
            store
                .reader
                .list_claimable_messages(c, 50, None)
                .await
                .unwrap()
                .is_empty(),
            "{wrong:?} was offered laptop mail"
        );
    }
    assert_eq!(
        store
            .reader
            .pending_messages_for_agent(b.0, b.1, AgentKind::Other, None)
            .await
            .unwrap(),
        0,
        "the notice count declares no environment"
    );
    let listed = store
        .reader
        .list_messages(b.0, b.1, MessageBox::Inbox, 50)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].to_environment.as_ref().map(|l| l.as_str()),
        Some("laptop")
    );

    // Control: shared mail reaches a caller that declares nothing.
    let shared = store
        .writer
        .insert_message(sanitized(message(a, b, "for anyone")))
        .await
        .unwrap();
    let popped = store
        .writer
        .pop_message(in_environment(b, None), None)
        .await
        .unwrap()
        .expect("shared mail pops without a label");
    assert_eq!(popped.id, shared);

    // Control: the declaring caller sees and claims it, exactly once.
    let laptop = in_environment(b, Some("laptop"));
    let offered = store
        .reader
        .list_claimable_messages(laptop.clone(), 50, None)
        .await
        .unwrap();
    assert_eq!(offered.iter().map(|m| m.id).collect::<Vec<_>>(), [id]);
    let popped = store
        .writer
        .pop_message(laptop.clone(), None)
        .await
        .unwrap()
        .expect("the laptop claims its mail");
    assert_eq!(popped.id, id);
    assert_eq!(popped.state, MessageState::Claimed);
    assert!(
        store
            .writer
            .pop_message(laptop, Some(id))
            .await
            .unwrap()
            .is_none()
    );
}

/// The label is routing, not a key: declaring the right label from another
/// project's inbox claims nothing, by id or by queue, and the message stays
/// pending for its own project (#3008). Control: the recipient project's
/// caller with the label claims it.
#[tokio::test]
async fn another_projects_caller_cannot_claim_environment_mail_even_with_the_label() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let other_ws = project(&store, "elsewhere", "receiver").await;
    let mut addressed = message(a, b, "for the laptop");
    addressed.to_environment = Some(label("laptop"));
    let id = store
        .writer
        .insert_message(sanitized(addressed))
        .await
        .unwrap();

    for foreign in [a, other_ws] {
        let c = in_environment(foreign, Some("laptop"));
        assert!(
            store
                .writer
                .pop_message(c.clone(), Some(id))
                .await
                .unwrap()
                .is_none(),
            "a foreign inbox claimed laptop mail by id"
        );
        assert!(
            store
                .writer
                .pop_message(c.clone(), None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .reader
                .list_claimable_messages(c, 50, None)
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        store
            .reader
            .list_messages(b.0, b.1, MessageBox::Inbox, 50)
            .await
            .unwrap()
            .len(),
        1,
        "the message stays pending for its own inbox"
    );
    let popped = store
        .writer
        .pop_message(in_environment(b, Some("laptop")), Some(id))
        .await
        .unwrap()
        .expect("control: the recipient's laptop claims it");
    assert_eq!(popped.id, id);
}

/// Two callers declaring the same label race for one claim-once message
/// (#3008, invariant #16): by id and by queue, exactly one wins, and the
/// message is claimed once.
#[tokio::test]
async fn two_callers_declaring_the_same_environment_claim_once() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let a = project(&store, "team", "sender").await;
    let b = project(&store, "team", "receiver").await;
    let laptop = in_environment(b, Some("laptop"));
    for by_id in [true, false] {
        let mut addressed = message(a, b, "for the laptop");
        addressed.to_environment = Some(label("laptop"));
        let id = store
            .writer
            .insert_message(sanitized(addressed))
            .await
            .unwrap();
        let target = by_id.then_some(id);
        let (left, right) = tokio::join!(
            store.writer.pop_message(laptop.clone(), target),
            store.writer.pop_message(laptop.clone(), target),
        );
        let winners: Vec<_> = [left.unwrap(), right.unwrap()]
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(winners.len(), 1, "by_id={by_id}: exactly one claim");
        assert_eq!(winners[0].id, id);
        assert!(
            store
                .writer
                .pop_message(laptop.clone(), Some(id))
                .await
                .unwrap()
                .is_none()
        );
    }
}

/// Seal a handoff or message as the writer requires, with the built-in rules.
fn sanitized<T: ai_memory_core::Scrub>(value: T) -> ai_memory_core::Sanitized<T> {
    ai_memory_core::Sanitized::new(value, &ai_memory_core::Sanitizer::builtin())
}

fn edit(subject: &str, body: &str) -> ai_memory_core::Sanitized<ai_memory_core::MessageEdit> {
    sanitized(ai_memory_core::MessageEdit {
        subject: Some(subject.into()),
        body: body.into(),
    })
}
