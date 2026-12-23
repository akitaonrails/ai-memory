//! Exercise the actual hook admission and worker snapshot against a local fake.

use super::*;
use ai_memory_llm::{ChatRequest, ChatResponse, LlmProvider, LlmResult};
use ai_memory_store::SessionConsolidationJob;
use std::sync::Mutex;
use tempfile::TempDir;

const SID: &str = "late-reply";
const ANSWER: &str = "The new index covers the lookup.";

#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

#[async_trait::async_trait]
impl LlmProvider for Recorder {
    fn name(&self) -> &'static str {
        "recorder"
    }
    fn model(&self) -> &str {
        "test"
    }
    async fn complete(&self, _: ChatRequest) -> LlmResult<ChatResponse> {
        panic!("only structured consolidation is expected")
    }
    async fn complete_structured_raw(
        &self,
        request: ChatRequest,
        _: serde_json::Value,
    ) -> LlmResult<serde_json::Value> {
        self.0
            .lock()
            .unwrap()
            .push(request.messages.into_iter().map(|m| m.content).collect());
        Ok(serde_json::json!({
            "title": "Index changes",
            "body_markdown": "Reviewed the query plan.",
            "tags": ["database"]
        }))
    }
}

fn event(kind: &str) -> HookEnvelope {
    HookEnvelope::from_query_and_body(
        crate::payload::HookQuery {
            event: kind.into(),
            agent: Some("claude-code".into()),
            ..Default::default()
        },
        serde_json::json!({"session_id": SID, "prompt": "Check the query plan"}),
    )
}

fn reply(key: &str, text: &str) -> HookEnvelope {
    let mut env = HookEnvelope::from_query_and_body(
        crate::payload::HookQuery {
            event: "stop".into(),
            agent: Some("claude-code".into()),
            capture_assistant: Some("1".into()),
            ingest_key: Some(key.into()),
            ..Default::default()
        },
        serde_json::json!({
            "session_id": SID,
            "_ai_memory_assistant": {"version": 1, "excerpt": text}
        }),
    );
    crate::assistant_capture::apply_assistant_backstop(&mut env, true, 2000);
    env
}

async fn send(state: &HookState, env: HookEnvelope) {
    process(state, env, None, Vec::new()).await.unwrap();
}

async fn fixture(tmp: &TempDir) -> (HookState, Arc<Recorder>) {
    let mut state = tests::make_state(tmp).await;
    let recorder = Arc::new(Recorder::default());
    state.consolidator = Some(Arc::new(Consolidator::new(
        state.reader.clone(),
        state.writer.clone(),
        state.wiki.clone(),
        recorder.clone(),
        state.workspace_id,
        state.project_id,
    )));
    state.consolidate_on_session_end = true;
    state.capture_assistant_enabled = true;
    state.session_consolidation_notify = Some(Arc::new(tokio::sync::Notify::new()));
    (state, recorder)
}

async fn ended(tmp: &TempDir) -> (HookState, Arc<Recorder>) {
    let (state, recorder) = fixture(tmp).await;
    send(&state, event("user-prompt-submit")).await;
    send(&state, event("session-end")).await;
    (state, recorder)
}

async fn claim(state: &HookState) -> Option<SessionConsolidationJob> {
    state
        .writer
        .claim_session_consolidation(Timestamp::now().as_microsecond(), 0)
        .await
        .unwrap()
}

async fn run(state: &HookState, job: &mut SessionConsolidationJob) {
    state
        .consolidator
        .as_ref()
        .unwrap()
        .consolidate_claimed_session(job, ai_memory_core::ActorContext::anonymous())
        .await
        .unwrap();
}

async fn complete(state: &HookState, job: SessionConsolidationJob) {
    state
        .writer
        .complete_session_consolidation(job)
        .await
        .unwrap();
}

async fn late_reply(after_completion: bool) {
    let tmp = TempDir::new().unwrap();
    let (state, recorder) = ended(&tmp).await;
    let mut job = claim(&state).await.unwrap();
    let generation = job.generation();
    let baton = || {
        state.reader.latest_open_handoff(
            state.workspace_id,
            state.project_id,
            None,
            ai_memory_core::OwnerFilter::Any,
        )
    };
    let original = baton().await.unwrap().unwrap().scope.id;
    run(&state, &mut job).await;
    assert!(!recorder.0.lock().unwrap()[0].contains(ANSWER));
    if after_completion {
        complete(&state, job).await;
        send(&state, reply("late", ANSWER)).await;
    } else {
        // The provider has returned but the queue still holds the lease.
        send(&state, reply("late", ANSWER)).await;
        send(
            &state,
            reply("another", "The planner chose a covering scan."),
        )
        .await;
        complete(&state, job).await;
    }
    let mut next = claim(&state).await.expect("missed reply needs a follow-up");
    assert_eq!((next.generation(), next.attempts()), (generation, 1));
    assert!(claim(&state).await.is_none());
    run(&state, &mut next).await;
    complete(&state, next).await;
    assert!(recorder.0.lock().unwrap()[1].contains(ANSWER));
    if !after_completion {
        assert!(recorder.0.lock().unwrap()[1].contains("covering scan"));
    }
    send(&state, reply("late", ANSWER)).await;
    send(&state, reply("other-key", ANSWER)).await;
    send(&state, reply("blank", "   ")).await;
    send(&state, event("session-end")).await;
    assert!(claim(&state).await.is_none());
    assert_eq!(baton().await.unwrap().unwrap().scope.id, original);
    assert_eq!(recorder.0.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn late_stop_after_worker_snapshot() {
    late_reply(false).await;
}

#[tokio::test]
async fn late_stop_after_completion() {
    late_reply(true).await;
}

#[tokio::test]
async fn pending_and_claimed_before_read_need_only_one_pass() {
    let tmp = TempDir::new().unwrap();
    let (state, recorder) = ended(&tmp).await;
    send(&state, reply("pending", ANSWER)).await;
    let mut job = claim(&state).await.unwrap();
    send(
        &state,
        reply("before-read", "Verified the query. password=syntheticvalue"),
    )
    .await;
    run(&state, &mut job).await;
    // A retry with different raw text that scrubs to the same stored answer.
    send(
        &state,
        reply("retry", "Verified the query. password=anotherfixture"),
    )
    .await;
    complete(&state, job).await;
    assert!(claim(&state).await.is_none());
    let calls = recorder.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].contains(ANSWER) && calls[0].contains("Verified the query."));
    assert!(!calls[0].contains("syntheticvalue"));
}

#[tokio::test]
async fn only_a_live_in_scope_reply_can_refresh_an_existing_end_job() {
    let tmp = TempDir::new().unwrap();
    let (mut state, _) = ended(&tmp).await;
    let job = claim(&state).await.unwrap();
    let sid = job.session_id();
    complete(&state, job).await;
    let mut foreign = reply("foreign", "Another project's answer");
    foreign.project_override = Some("other-project".into());
    send(&state, foreign).await;
    let mut suppressed = reply("suppressed", "suppressed answer");
    suppressed.consolidate_off = true;
    send(&state, suppressed).await;
    let mut imported = reply("import", "imported answer");
    imported.ingest_retain = true;
    send(&state, imported).await;
    send(
        &state,
        reply(&format!("recovery_{}", "a".repeat(55)), "recovered answer"),
    )
    .await;
    let mut failure = event("stop");
    failure.body_excerpt = Some("failure details".into());
    send(&state, failure).await;
    state.consolidate_on_session_end = false;
    send(&state, reply("disabled", "disabled answer")).await;
    state.consolidate_on_session_end = true;
    assert!(claim(&state).await.is_none());
    let rows = state.reader.observations_for_session(sid).await.unwrap();
    assert!(
        rows.iter()
            .any(|o| o.project_id != state.project_id && o.body == "Another project's answer")
    );
    send(&state, reply("control", ANSWER)).await;
    assert_eq!(claim(&state).await.unwrap().session_id(), sid);
}

#[tokio::test]
async fn a_reply_outside_the_worker_projection_cannot_refresh_a_different_project() {
    let tmp = TempDir::new().unwrap();
    let (state, _) = ended(&tmp).await;
    complete(&state, claim(&state).await.unwrap()).await;
    for index in 0..4 {
        let mut foreign = reply(&format!("foreign-{index}"), "Elsewhere");
        foreign.project_override = Some("other-project".into());
        send(&state, foreign).await;
    }
    send(&state, reply("local", ANSWER)).await;
    assert!(claim(&state).await.is_none());
}

#[tokio::test]
async fn no_end_job_means_no_late_opt_in() {
    let tmp = TempDir::new().unwrap();
    let (state, _) = fixture(&tmp).await;
    send(&state, event("user-prompt-submit")).await;
    let mut end = event("session-end");
    end.consolidate_off = true;
    send(&state, end).await;
    send(&state, reply("late", ANSWER)).await;
    assert!(claim(&state).await.is_none());
}

#[tokio::test]
async fn resumed_work_waits_for_its_own_end_and_supersedes_a_missed_reply() {
    for kind in ["user-prompt-submit", "post-tool-use"] {
        let tmp = TempDir::new().unwrap();
        let (state, _) = ended(&tmp).await;
        let mut job = claim(&state).await.unwrap();
        let old = job.generation();
        run(&state, &mut job).await;
        send(&state, reply("late", ANSWER)).await;
        send(&state, event(kind)).await;
        send(&state, reply("new", "The next turn's answer")).await;
        assert!(claim(&state).await.is_none());
        if kind == "post-tool-use" {
            send(&state, event("session-end")).await;
            complete(&state, job).await;
        } else {
            complete(&state, job).await;
            assert!(claim(&state).await.is_none());
            send(&state, event("session-end")).await;
        }
        let next = claim(&state).await.unwrap();
        assert!(next.generation() > old);
        assert!(claim(&state).await.is_none());
    }
}

#[tokio::test]
async fn failed_refresh_rolls_back_the_reply_and_ingest_key() {
    let tmp = TempDir::new().unwrap();
    let (state, _) = ended(&tmp).await;
    let job = claim(&state).await.unwrap();
    let sid = job.session_id();
    complete(&state, job).await;
    let db = rusqlite::Connection::open(tmp.path().join("db/memory.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_refresh BEFORE UPDATE ON session_consolidation_jobs
        BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
    )
    .unwrap();
    assert!(
        process(&state, reply("delivery", ANSWER), None, vec![])
            .await
            .is_err()
    );
    assert!(
        state
            .reader
            .observations_for_session(sid)
            .await
            .unwrap()
            .iter()
            .all(|o| o.body != ANSWER)
    );
    db.execute_batch("DROP TRIGGER refuse_refresh").unwrap();
    send(&state, reply("delivery", ANSWER)).await;
    assert!(claim(&state).await.is_some());
}

#[tokio::test]
async fn late_replies_never_reset_failure_backoff_or_revive_exhausted_work() {
    let tmp = TempDir::new().unwrap();
    let (state, _) = ended(&tmp).await;
    let mut now = Timestamp::now().as_microsecond();
    for attempt in 1..=ai_memory_store::SESSION_CONSOLIDATION_MAX_ATTEMPTS {
        let job = state
            .writer
            .claim_session_consolidation(now, 0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.attempts(), attempt);
        send(
            &state,
            reply(&format!("during-{attempt}"), &format!("answer {attempt}")),
        )
        .await;
        now += 60_000_000;
        state
            .writer
            .fail_session_consolidation(job, "fixture".into(), Some(now))
            .await
            .unwrap();
        send(
            &state,
            reply(
                &format!("after-{attempt}"),
                &format!("correction {attempt}"),
            ),
        )
        .await;
        assert!(
            state
                .writer
                .claim_session_consolidation(now - 1, 0)
                .await
                .unwrap()
                .is_none()
        );
    }
    assert!(
        state
            .writer
            .claim_session_consolidation(now, 0)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn restart_reclaims_missed_reply_and_rejects_stale_completion() {
    let tmp = TempDir::new().unwrap();
    let (state, _) = ended(&tmp).await;
    let mut stale = claim(&state).await.unwrap();
    run(&state, &mut stale).await;
    send(&state, reply("late", ANSWER)).await;
    state.reader.close();
    state.writer.checkpoint_and_close().await;
    drop(state);
    let (state, recorder) = fixture(&tmp).await;
    let now = Timestamp::now().as_microsecond();
    let mut fresh = state
        .writer
        .claim_session_consolidation(now, now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fresh.attempts(), stale.attempts());
    assert!(
        state
            .writer
            .complete_session_consolidation(stale)
            .await
            .is_err()
    );
    run(&state, &mut fresh).await;
    complete(&state, fresh).await;
    assert!(recorder.0.lock().unwrap()[0].contains(ANSWER));
    assert!(claim(&state).await.is_none());
}

#[tokio::test]
async fn agent_page_is_kept_without_a_refresh() {
    let tmp = TempDir::new().unwrap();
    let (state, recorder) = ended(&tmp).await;
    let mut job = claim(&state).await.unwrap();
    let path = format!("sessions/{}.md", job.session_id());
    state
        .wiki
        .write_page(ai_memory_wiki::WritePageRequest {
            workspace_id: state.workspace_id,
            project_id: state.project_id,
            path: PagePath::new(path.clone()).unwrap(),
            frontmatter: serde_json::json!({"consolidated_by":"agent"}),
            body: "Curated by the agent".into(),
            tier: ai_memory_core::Tier::Episodic,
            pinned: false,
            title: None,
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
    run(&state, &mut job).await;
    complete(&state, job).await;
    send(&state, reply("late", ANSWER)).await;
    assert!(claim(&state).await.is_none());
    assert!(recorder.0.lock().unwrap().is_empty());
    assert!(
        state
            .reader
            .page_body_by_ids(state.workspace_id, state.project_id, &path)
            .await
            .unwrap()
            .unwrap()
            .body
            .contains("Curated by the agent")
    );
}
