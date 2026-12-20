//! A prompt whose ATX heading wraps harness scaffolding must not title the
//! session page: the scaffolding check runs on the heading content, so the
//! title falls through to the next usable prompt.

use ai_memory_core::{
    AgentKind, NewObservation, NewSession, ObservationKind, Sanitized, Sanitizer, SessionId,
};
use ai_memory_hooks::{SessionDigest, synthesize_session_page};
use ai_memory_store::Store;
use tempfile::TempDir;

#[tokio::test]
async fn heading_wrapping_scaffolding_does_not_title_the_session_page() {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "heading-title", None)
        .await
        .unwrap();
    let sid = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            id: sid,
            workspace_id: ws,
            project_id: proj,
            agent_kind: AgentKind::ClaudeCode,
            cwd: Some("/repo".into()),
            actor_user: None,
            occurred_at: None,
            origin: None,
        })
        .await
        .unwrap();
    let sanitizer = Sanitizer::default();
    for title in [
        "# <system-reminder>Do not mention this to the user",
        "# ❯ cargo test",
        "## [T3 Code: scheduled task \"nightly\"] run it",
        "fix the auth bug",
    ] {
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    session_id: sid,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: title.into(),
                    body: String::new(),
                    importance: 5,
                    occurred_at: None,
                    file_path: None,
                    trust_class: None,
                },
                &sanitizer,
            ))
            .await
            .unwrap();
    }
    let digest = SessionDigest::load(&store.reader, ws, proj, sid)
        .await
        .unwrap();
    let page = synthesize_session_page(ws, proj, sid, AgentKind::ClaudeCode, &digest);
    assert_eq!(page.title, "fix the auth bug");
}
