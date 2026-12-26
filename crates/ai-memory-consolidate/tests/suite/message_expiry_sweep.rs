//! The forget sweep's expired-mail pass (#2857).
//!
//! An inbox message with `expires_at` is hidden once that instant passes, and
//! the sweep of its recipient project deletes it. A dry run reports the same
//! count and deletes nothing. Messages have no Markdown file, so the pass runs
//! without a wiki handle.

use ai_memory_consolidate::run_sweep;
use ai_memory_core::{AgentKind, MessageNature, NewAgentMessage, ProjectId, WorkspaceId};
use ai_memory_store::{DecayParams, Store};
use tempfile::TempDir;

fn notice(
    from: (WorkspaceId, ProjectId),
    to: (WorkspaceId, ProjectId),
    expires: bool,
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
        subject: None,
        body: "main moved".into(),
        nature: MessageNature::Unknown,
        intent: None,
        to_environment: None,
        evidence: None,
        expires_at: expires.then(|| jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1)),
        broadcast: false,
    }
}

#[tokio::test]
async fn the_sweep_deletes_expired_inbox_mail_and_a_dry_run_only_counts_it() {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store.writer.get_or_create_workspace("team").await.unwrap();
    let a = store
        .writer
        .get_or_create_project(ws, "sender".to_string(), None)
        .await
        .unwrap();
    let b = store
        .writer
        .get_or_create_project(ws, "receiver".to_string(), None)
        .await
        .unwrap();
    store
        .writer
        .insert_message(sanitized(notice((ws, a), (ws, b), true)))
        .await
        .unwrap();
    store
        .writer
        .insert_message(sanitized(notice((ws, a), (ws, b), false)))
        .await
        .unwrap();
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "UPDATE agent_messages SET expires_at = ?1 WHERE expires_at IS NOT NULL",
            [jiff::Timestamp::now().as_microsecond() - 1],
        )
        .unwrap();
    let rows = || {
        rusqlite::Connection::open(store.db_path())
            .unwrap()
            .query_row("SELECT COUNT(*) FROM agent_messages", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };

    let params = DecayParams::default();
    let dry = run_sweep(&store.reader, &store.writer, None, ws, b, &params, true)
        .await
        .unwrap();
    assert_eq!(dry.expired_messages, 1);
    assert_eq!(rows(), 2, "a dry run deletes nothing");

    let sender_side = run_sweep(&store.reader, &store.writer, None, ws, a, &params, false)
        .await
        .unwrap();
    assert_eq!(
        sender_side.expired_messages, 0,
        "the sender's sweep leaves the recipient's inbox alone"
    );

    let real = run_sweep(&store.reader, &store.writer, None, ws, b, &params, false)
        .await
        .unwrap();
    assert_eq!(real.expired_messages, 1);
    assert_eq!(rows(), 1, "only the message without an expiry is left");
}

/// Seal a handoff or message as the writer requires, with the built-in rules.
fn sanitized<T: ai_memory_core::Scrub>(value: T) -> ai_memory_core::Sanitized<T> {
    ai_memory_core::Sanitized::new(value, &ai_memory_core::Sanitizer::builtin())
}
