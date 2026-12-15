//! #2869: auto-improve proposals that link a known page by its title get a
//! link to that page's path, whether the page exists or is another proposal
//! of the same run. A patch only changes the text the reviewer wrote.

use ai_memory_core::{
    AgentKind, NewObservation, NewSession, ObservationKind, PagePath, ProjectId, Sanitized,
    Sanitizer, SessionId, Tier, TrustClass, WorkspaceId,
};
use ai_memory_llm::{ChatRequest, ChatResponse, LlmProvider, LlmResult};
use ai_memory_store::Store;
use ai_memory_wiki::{Wiki, WritePageRequest};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{AutoImproveReviewConfig, run_auto_improve_review};

struct ScriptedLlm(Value);

#[async_trait::async_trait]
impl LlmProvider for ScriptedLlm {
    fn name(&self) -> &'static str {
        "scripted"
    }
    fn model(&self) -> &str {
        "scripted"
    }
    async fn complete(&self, _: ChatRequest) -> LlmResult<ChatResponse> {
        unreachable!("structured completion only")
    }
    async fn complete_structured_raw(&self, _: ChatRequest, _: Value) -> LlmResult<Value> {
        Ok(self.0.clone())
    }
}

const PROMPT: &str = "Check daily rotation and verify the retention period.";

async fn fixture(tmp: &TempDir) -> (Store, Wiki, WorkspaceId, ProjectId, SessionId) {
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "proj", None)
        .await
        .unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone())
        .unwrap()
        .with_store_reader(store.reader.clone());
    let session = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: session,
            workspace_id: ws,
            project_id: proj,
            agent_kind: AgentKind::ClaudeCode,
            cwd: None,
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    store
        .writer
        .insert_observation(Sanitized::new(
            NewObservation {
                occurred_at: None,
                session_id: session,
                workspace_id: ws,
                project_id: proj,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "user-prompt".into(),
                body: PROMPT.into(),
                importance: 5,
                file_path: None,
                trust_class: Some(TrustClass::from_observation_kind(
                    ObservationKind::UserPrompt,
                )),
            },
            &Sanitizer::builtin(),
        ))
        .await
        .unwrap();
    (store, wiki, ws, proj, session)
}

async fn seed(wiki: &Wiki, ws: WorkspaceId, proj: ProjectId, path: &str, title: &str, body: &str) {
    wiki.write_page(WritePageRequest {
        workspace_id: ws,
        project_id: proj,
        path: PagePath::new(path).unwrap(),
        frontmatter: json!({ "title": title }),
        body: body.into(),
        tier: Tier::Semantic,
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
}

fn cfg() -> AutoImproveReviewConfig {
    AutoImproveReviewConfig {
        min_observations: 1,
        min_session_duration_secs: 0,
        ..Default::default()
    }
}

#[tokio::test]
async fn full_page_proposals_link_existing_and_sibling_pages_by_path() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, ws, proj, session) = fixture(&tmp).await;
    seed(
        &wiki,
        ws,
        proj,
        "procedures/rotate-logs.md",
        "Rotate service logs",
        "# Rotate service logs\n\n## Steps\n\nRun logrotate.\n",
    )
    .await;
    let response = json!({
        "summary": "review",
        "proposals": [
            {
                "path": "procedures/check-logs.md",
                "title": "Check logs",
                "kind": "procedure",
                "operation": "create",
                "edit_mode": "full_page",
                "confidence": 0.9,
                "rationale": "repeated check",
                "evidence": [PROMPT],
                "body_markdown": "# Check logs\n\nSee [[Rotate service logs]], \
                                  [[Weekly audit]] and [[Not written yet]]."
            },
            {
                "path": "gotchas/weekly-audit.md",
                "title": "Weekly audit",
                "kind": "gotcha",
                "operation": "create",
                "edit_mode": "full_page",
                "confidence": 0.9,
                "rationale": "repeated check",
                "evidence": [PROMPT],
                "body_markdown": "# Weekly audit\n\nAudit retention weekly."
            }
        ],
        "rejected_candidates": []
    });
    let report = run_auto_improve_review(
        &store.reader,
        &ScriptedLlm(response),
        ws,
        proj,
        session,
        cfg(),
    )
    .await
    .unwrap();
    let check = report
        .proposals
        .iter()
        .find(|p| p.path == "procedures/check-logs.md")
        .unwrap_or_else(|| panic!("proposal kept: {:?}", report.rejected_candidates));
    assert_eq!(
        check.body_markdown,
        "# Check logs\n\nSee [[procedures/rotate-logs.md|Rotate service logs]], \
         [[gotchas/weekly-audit.md|Weekly audit]] and [[Not written yet]]."
    );
}

/// The duplicate-path/title check must see every page in the project, not
/// just the 100-page recency window the reviewer briefing carries: a page
/// older than that window still owns its path and title.
#[tokio::test]
async fn duplicate_check_covers_pages_outside_the_briefing_window() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, ws, proj, session) = fixture(&tmp).await;
    // 101 durable pages: the oldest is pushed out of the 100-page briefing.
    for i in 0..101 {
        seed(
            &wiki,
            ws,
            proj,
            &format!("gotchas/lesson-{i:03}.md"),
            &format!("Lesson {i:03}"),
            &format!("# Lesson {i:03}\n\nBody {i}.\n"),
        )
        .await;
    }
    let response = json!({
        "summary": "review",
        "proposals": [
            {
                "path": "gotchas/new-path.md",
                "title": "Lesson 000",
                "kind": "gotcha",
                "operation": "create",
                "edit_mode": "full_page",
                "confidence": 0.9,
                "rationale": "repeated lesson",
                "evidence": [PROMPT],
                "body_markdown": "# Lesson 000\n\nA duplicate of the oldest page."
            }
        ],
        "rejected_candidates": []
    });
    let report = run_auto_improve_review(
        &store.reader,
        &ScriptedLlm(response),
        ws,
        proj,
        session,
        cfg(),
    )
    .await
    .unwrap();
    assert!(
        report.proposals.is_empty(),
        "a title owned by a page outside the briefing window must still be refused: {:?}",
        report
            .proposals
            .iter()
            .map(|p| p.path.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        report
            .rejected_candidates
            .iter()
            .any(|c| c.reason == "duplicate_existing_title"),
        "expected duplicate_existing_title, got {:?}",
        report
            .rejected_candidates
            .iter()
            .map(|c| c.reason.as_str())
            .collect::<Vec<_>>()
    );
}

/// The full-project duplicate index keeps the reviewer's `sessions/`
/// exclusion: a session page's title does not block a durable page.
#[tokio::test]
async fn session_page_titles_do_not_block_a_durable_proposal() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, ws, proj, session) = fixture(&tmp).await;
    seed(
        &wiki,
        ws,
        proj,
        "sessions/earlier.md",
        "Rotate logs daily",
        "# Rotate logs daily\n\nSession summary.\n",
    )
    .await;
    let response = json!({
        "summary": "review",
        "proposals": [
            {
                "path": "gotchas/rotate-logs-daily.md",
                "title": "Rotate logs daily",
                "kind": "gotcha",
                "operation": "create",
                "edit_mode": "full_page",
                "confidence": 0.9,
                "rationale": "repeated lesson",
                "evidence": [PROMPT],
                "body_markdown": "# Rotate logs daily\n\nCheck daily rotation."
            }
        ],
        "rejected_candidates": []
    });
    let report = run_auto_improve_review(
        &store.reader,
        &ScriptedLlm(response),
        ws,
        proj,
        session,
        cfg(),
    )
    .await
    .unwrap();
    assert_eq!(
        report
            .proposals
            .iter()
            .map(|p| p.path.as_str())
            .collect::<Vec<_>>(),
        vec!["gotchas/rotate-logs-daily.md"],
        "rejected: {:?}",
        report
            .rejected_candidates
            .iter()
            .map(|c| c.reason.as_str())
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_patch_repoints_only_the_reviewer_s_own_text() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, ws, proj, session) = fixture(&tmp).await;
    seed(
        &wiki,
        ws,
        proj,
        "notes/retention.md",
        "Retention notes",
        "# Retention notes\n\nThirty days.\n",
    )
    .await;
    let base =
        "# Rotate service logs\n\n## Steps\n\nRun logrotate. Base mentions [[Retention notes]].\n";
    seed(
        &wiki,
        ws,
        proj,
        "procedures/rotate-logs.md",
        "Rotate service logs",
        base,
    )
    .await;
    let response = json!({
        "summary": "review",
        "proposals": [
            {
                "path": "procedures/rotate-logs.md",
                "title": "Rotate service logs",
                "kind": "procedure",
                "operation": "create_or_update",
                "edit_mode": "patch",
                "confidence": 0.9,
                "rationale": "verify retention",
                "evidence": [PROMPT],
                "body_markdown": "",
                "edits": [{
                    "op": "append",
                    "anchor": "## Steps",
                    "content": "Then verify against [[Retention notes]]."
                }]
            }
        ],
        "rejected_candidates": []
    });
    let report = run_auto_improve_review(
        &store.reader,
        &ScriptedLlm(response),
        ws,
        proj,
        session,
        cfg(),
    )
    .await
    .unwrap();
    let [patch] = report.proposals.as_slice() else {
        panic!(
            "one proposal expected: {:?} {:?}",
            report.proposals, report.rejected_candidates
        );
    };
    assert_eq!(
        patch.edits[0].content,
        "Then verify against [[notes/retention.md|Retention notes]]."
    );
    assert!(
        patch
            .body_markdown
            .contains("Then verify against [[notes/retention.md|Retention notes]]."),
        "{}",
        patch.body_markdown
    );
    assert!(
        patch
            .body_markdown
            .contains("Base mentions [[Retention notes]]."),
        "the existing page's own text is not rewritten: {}",
        patch.body_markdown
    );
}
