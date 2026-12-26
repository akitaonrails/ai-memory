//! A colliding proposal must not destroy the run it arrived with.
//!
//! `stage_run` inserted each proposal blind inside one transaction, so the
//! partial UNIQUE index on pending targets aborted the whole thing via `?`:
//! the run row, every non-colliding proposal beside it, and the paid LLM call
//! that produced them were all lost. It fires with a single operator, through
//! the path the prompt itself recommends.

use ai_memory_core::{ActorContext, IdentityKey, NewPage, PagePath, ProjectId, Tier, WorkspaceId};
use ai_memory_store::{
    AutoImproveProposalOperation, NewAutoImproveProposal, StageAutoImproveRun, Store,
};
use sha2::Digest as _;

fn proposal(path: &str, title: &str) -> NewAutoImproveProposal {
    NewAutoImproveProposal {
        operation: AutoImproveProposalOperation::Create,
        target_path: PagePath::new(path).unwrap(),
        kind: "rule".into(),
        title: title.into(),
        confidence: 0.9,
        rationale: "because".into(),
        evidence_json: serde_json::json!([]),
        body_markdown: format!("# {title}\n\nbody"),
        artifact_sha256: None,
        edit_mode: None,
        patch_json: None,
        expected_base_body_sha256: None,
    }
}

fn update_proposal(path: &str, title: &str) -> NewAutoImproveProposal {
    NewAutoImproveProposal {
        operation: AutoImproveProposalOperation::Update,
        ..proposal(path, title)
    }
}

async fn seed_page(store: &Store, ws: WorkspaceId, proj: ProjectId, path: &str) {
    store
        .writer
        .upsert_page(NewPage {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new(path).unwrap(),
            title: path.to_string(),
            body: format!("# {path}\n\nexisting body"),
            tier: Tier::Semantic,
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
        .unwrap();
}

fn run(
    ws: WorkspaceId,
    proj: ProjectId,
    proposals: Vec<NewAutoImproveProposal>,
) -> StageAutoImproveRun {
    StageAutoImproveRun {
        sanitizer: ai_memory_core::Sanitizer::builtin(),
        workspace_id: ws,
        project_id: proj,
        session_id: None,
        proposals,
        proposal_actor: ActorContext::anonymous(),
        warnings_json: serde_json::json!([]),
        rejected_candidates_json: serde_json::json!([]),
        config_json: serde_json::json!({}),
        summary: Some("s".into()),
        provider: None,
        model: None,
    }
}

async fn scope(store: &Store) -> (WorkspaceId, ProjectId) {
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "p".to_string(), None)
        .await
        .unwrap();
    (ws, proj)
}

#[tokio::test]
async fn malformed_direct_owner_keys_cannot_create_hidden_pending_buckets() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let error = store
        .writer
        .stage_auto_improve_run_for_owner(
            run(ws, proj, vec![proposal("_rules/hidden.md", "Hidden")]),
            Some(IdentityKey::User(" ".into())),
        )
        .await
        .expect_err("a directly constructed blank owner must be rejected");
    assert!(error.to_string().contains("normalized identity"));
    assert!(
        store
            .reader
            .list_auto_improve_proposals(ws, proj, None, 10)
            .await
            .unwrap()
            .is_empty(),
        "validation must happen before the run transaction is committed"
    );
}

/// A second run targeting an already-pending path keeps its own run row and its
/// unrelated proposal; only the duplicate is skipped, and it is reported.
#[tokio::test]
async fn a_colliding_proposal_does_not_destroy_the_run() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let first = store
        .writer
        .stage_auto_improve_run_for_owner(
            run(ws, proj, vec![proposal("_slots/current-focus.md", "Focus")]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(first.proposal_ids.len(), 1);
    assert!(first.skipped.is_empty());

    // Second run: one duplicate target + one perfectly good new proposal.
    let second = store
        .writer
        .stage_auto_improve_run_for_owner(
            run(
                ws,
                proj,
                vec![
                    proposal("_slots/current-focus.md", "Focus again"),
                    proposal("_rules/unrelated.md", "Unrelated"),
                ],
            ),
            None,
        )
        .await
        .unwrap();

    assert_eq!(
        second.proposal_ids.len(),
        1,
        "the non-colliding proposal must still be staged"
    );
    assert_eq!(
        second.skipped.len(),
        1,
        "the duplicate is reported, not silent"
    );
    assert_eq!(second.skipped[0].target_path, "_slots/current-focus.md");
}

/// A batch that contradicts itself is refused wholesale, and must keep being
/// refused: two proposals for one page mean the model emitted conflicting
/// suggestions, and picking one arbitrarily is worse than failing. This is a
/// different situation from colliding with an EARLIER run's pending proposal,
/// which is skipped per-proposal so the rest of the run survives.
#[tokio::test]
async fn duplicate_targets_within_one_run_still_fail_the_run() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let result = store
        .writer
        .stage_auto_improve_run_for_owner(
            run(
                ws,
                proj,
                vec![
                    proposal("_slots/current-focus.md", "First"),
                    proposal("_slots/current-focus.md", "Second"),
                ],
            ),
            None,
        )
        .await;
    assert!(result.is_err(), "a self-contradicting batch is refused");

    // …and nothing from it is left behind.
    assert!(
        store
            .reader
            .list_auto_improve_proposals(ws, proj, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

/// The one-pending-per-target rule must be right in BOTH modes, from one index.
///
/// V42 folds the operator into the unique key through `COALESCE(actor, '')`:
/// unattributed rows (single operator, or any caller the server cannot name)
/// all land in one bucket and keep the original invariant, while distinct
/// operators get their own. A plain `UNIQUE (…, staged_by_actor_user)` would
/// NOT do this — SQLite treats NULLs as distinct, so every existing
/// single-operator database would silently start accepting unlimited pending
/// proposals per page.
///
/// The key is the actor's qualified identity storage key
/// (`IdentityKey::storage_key()`), not a `users(id)`: operators asserted by a
/// trusted proxy have no row, so keying on the id would leave every one of them
/// NULL and collapse them all back into a single bucket — the exact collision
/// this index exists to break.
#[tokio::test]
async fn pending_uniqueness_is_per_operator_without_weakening_single_user() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    // Buckets are the contract's storage keys, built through the API so this
    // test exercises the same encoding the servers stamp.
    let staged_by = |actor: Option<&str>| {
        (
            run(ws, proj, vec![proposal("_rules/style.md", "Style")]),
            actor.map(|name| IdentityKey::User(name.into())),
        )
    };

    // --- single-operator behaviour is untouched: unattributed rows collapse
    // into one bucket, so the second pending proposal is still refused.
    let (input, owner) = staged_by(None);
    let first = store
        .writer
        .stage_auto_improve_run_for_owner(input, owner)
        .await
        .unwrap();
    assert_eq!(first.proposal_ids.len(), 1);
    let (input, owner) = staged_by(None);
    let second = store
        .writer
        .stage_auto_improve_run_for_owner(input, owner)
        .await
        .unwrap();
    assert!(
        second.proposal_ids.is_empty() && second.skipped.len() == 1,
        "an unattributed duplicate must still be refused, as before V42"
    );

    // --- multi-operator: two proxy-asserted humans, neither with a `users`
    // row, must not block each other on the same page.
    let (input, owner) = staged_by(Some("alice"));
    let alices = store
        .writer
        .stage_auto_improve_run_for_owner(input, owner)
        .await
        .unwrap();
    assert_eq!(
        alices.proposal_ids.len(),
        1,
        "one operator's pending proposal must not block another's for the same page"
    );
    assert!(alices.skipped.is_empty());

    let (input, owner) = staged_by(Some("bob"));
    let bobs = store
        .writer
        .stage_auto_improve_run_for_owner(input, owner)
        .await
        .unwrap();
    assert_eq!(bobs.proposal_ids.len(), 1);
    assert!(bobs.skipped.is_empty());

    // …and Alice still cannot stack two of her own.
    let (input, owner) = staged_by(Some("alice"));
    let alice_again = store
        .writer
        .stage_auto_improve_run_for_owner(input, owner)
        .await
        .unwrap();
    assert_eq!(alice_again.skipped.len(), 1);
}

/// Only the UNIQUE collision may be swallowed.
///
/// `ErrorCode::ConstraintViolation` is the PRIMARY code that NOT NULL, CHECK, FK
/// and `RAISE(ABORT)` failures all share, and `auto_improve_proposals` carries
/// CHECKs on `status`/`operation`, FKs to four tables, and a workspace/project
/// pairing trigger. Accepting the primary code relabels any of those "a proposal
/// is already pending review for this path" and drops the proposal, so a broken
/// schema contract looks like ordinary contention and nothing ever reports it.
#[tokio::test]
async fn a_non_unique_constraint_failure_is_not_reported_as_a_pending_collision() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    // Stand-in for the constraints the table already has, reached with a target
    // path the test controls: same primary code as the pending-collision index,
    // different extended one.
    {
        let conn =
            rusqlite::Connection::open(tmp.path().join("db").join(ai_memory_store::DB_FILENAME))
                .unwrap();
        conn.execute_batch(
            "CREATE TRIGGER test_schema_contract \
             BEFORE INSERT ON auto_improve_proposals \
             FOR EACH ROW WHEN NEW.target_path = 'notes/contract.md' \
             BEGIN SELECT RAISE(ABORT, 'schema contract violated'); END;",
        )
        .unwrap();
    }

    let err = store
        .writer
        .stage_auto_improve_run_for_owner(
            run(ws, proj, vec![proposal("notes/contract.md", "Contract")]),
            None,
        )
        .await
        .expect_err("a schema-contract failure must surface, not be skipped");
    assert!(
        err.to_string().contains("schema contract violated"),
        "the real cause must reach the caller: {err}"
    );
    assert!(
        store
            .reader
            .list_auto_improve_proposals(ws, proj, None, 10)
            .await
            .unwrap()
            .is_empty(),
        "nothing may be staged by an aborted run"
    );

    // The genuine collision is still tolerated per-proposal.
    let first = store
        .writer
        .stage_auto_improve_run_for_owner(run(ws, proj, vec![proposal("notes/ok.md", "Ok")]), None)
        .await
        .unwrap();
    assert_eq!(first.proposal_ids.len(), 1);
    let again = store
        .writer
        .stage_auto_improve_run_for_owner(
            run(ws, proj, vec![proposal("notes/ok.md", "Ok again")]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(again.skipped.len(), 1);
    assert_eq!(
        again.skipped[0].reason,
        "a proposal is already pending review for this path"
    );
}

/// A UNIQUE failure is not necessarily the pending-target index. Confirm the
/// actual target/owner row before swallowing it so future schema constraints
/// cannot silently discard proposals.
#[tokio::test]
async fn an_unrelated_unique_failure_is_not_reported_as_a_pending_collision() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    store
        .writer
        .stage_auto_improve_run_for_owner(
            run(ws, proj, vec![proposal("notes/first.md", "Repeated title")]),
            None,
        )
        .await
        .unwrap();
    {
        let conn =
            rusqlite::Connection::open(tmp.path().join("db").join(ai_memory_store::DB_FILENAME))
                .unwrap();
        conn.execute_batch(
            "CREATE UNIQUE INDEX test_unique_proposal_title \
             ON auto_improve_proposals(title)",
        )
        .unwrap();
    }

    let error = store
        .writer
        .stage_auto_improve_run_for_owner(
            run(
                ws,
                proj,
                vec![proposal("notes/second.md", "Repeated title")],
            ),
            None,
        )
        .await
        .expect_err("an unrelated UNIQUE constraint must surface");
    assert!(
        error.to_string().contains("UNIQUE constraint failed"),
        "the real constraint must reach the caller: {error}"
    );
}

/// A create/update misclassification is ordinary LLM error, not corrupt state.
///
/// A `Create` proposal whose target already exists (or an `Update` whose target
/// is missing) used to `return Err` inside the staging transaction, discarding
/// the whole run — every sibling proposal and the run row — over one probabilistic
/// mislabel. Skip just the misclassified proposal, keep the rest, and report it,
/// exactly like a pending-target collision. Never coerce Create->Update: the
/// existing page can be pinned, and auto-applying would rewrite it.
#[tokio::test]
async fn a_create_on_an_existing_page_is_skipped_not_fatal() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    // A real, published page — not a pending proposal — at the collided path.
    seed_page(&store, ws, proj, "_rules/existing.md").await;

    let report = store
        .writer
        .stage_auto_improve_run_for_owner(
            run(
                ws,
                proj,
                vec![
                    proposal("_rules/existing.md", "Collides with a live page"),
                    proposal("_rules/fresh.md", "Perfectly fine"),
                ],
            ),
            None,
        )
        .await
        .unwrap();

    assert_eq!(
        report.proposal_ids.len(),
        1,
        "the non-colliding proposal must still be staged (a run row exists)"
    );
    assert_eq!(
        report.skipped.len(),
        1,
        "the misclassified create is reported"
    );
    assert_eq!(report.skipped[0].target_path, "_rules/existing.md");
    assert_eq!(
        report.skipped[0].reason,
        "create proposal target already exists"
    );

    let staged = store
        .reader
        .list_auto_improve_proposals(ws, proj, None, 10)
        .await
        .unwrap();
    assert_eq!(staged.len(), 1, "only the fresh proposal is persisted");
    assert_eq!(staged[0].target_path.as_str(), "_rules/fresh.md");
}

/// The symmetric misclassification: an `Update` aimed at a page that does not
/// exist must skip that proposal and keep the run and its siblings.
#[tokio::test]
async fn an_update_on_a_missing_page_is_skipped_not_fatal() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let report = store
        .writer
        .stage_auto_improve_run_for_owner(
            run(
                ws,
                proj,
                vec![
                    update_proposal("_rules/nonexistent.md", "Update of nothing"),
                    proposal("_rules/fresh.md", "Perfectly fine"),
                ],
            ),
            None,
        )
        .await
        .unwrap();

    assert_eq!(
        report.proposal_ids.len(),
        1,
        "the non-colliding proposal must still be staged (a run row exists)"
    );
    assert_eq!(
        report.skipped.len(),
        1,
        "the misclassified update is reported"
    );
    assert_eq!(report.skipped[0].target_path, "_rules/nonexistent.md");
    assert_eq!(
        report.skipped[0].reason,
        "update proposal target does not exist"
    );

    let staged = store
        .reader
        .list_auto_improve_proposals(ws, proj, None, 10)
        .await
        .unwrap();
    assert_eq!(staged.len(), 1, "only the fresh proposal is persisted");
    assert_eq!(staged[0].target_path.as_str(), "_rules/fresh.md");
}

/// GHSA-6fpm-xh8x-r46x: proposal text is model output and reaches `/admin`
/// pending detail, the diff and approval straight from the stored row, so the
/// store scrubs it with the caller's sanitizer before the insert. Stage a
/// fake credential in every text field, read it back through the real
/// reader, and prove it is redacted while ordinary text survives untouched.
#[tokio::test]
async fn staged_proposal_text_is_scrubbed_before_it_is_stored() {
    let secret = concat!("ghp_", "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF");
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let leaky = NewAutoImproveProposal {
        title: format!("title {secret}"),
        rationale: format!("rationale {secret}"),
        body_markdown: format!("# Leaky\n\ntoken {secret}\n"),
        evidence_json: serde_json::json!([{ "excerpt": format!("seen {secret}") }]),
        patch_json: Some(serde_json::json!([{
            "op": "replace_section",
            "content": format!("patched {secret}"),
            "nested": { "list": [format!("deep {secret}"), 7, null] },
        }])),
        ..proposal("_rules/leaky.md", "unused")
    };
    let control = proposal("_rules/control.md", "Ordinary \"quoted\" title");
    let staged = store
        .writer
        .stage_auto_improve_run(run(ws, proj, vec![leaky, control.clone()]))
        .await
        .unwrap();
    assert_eq!(staged.proposal_ids.len(), 2);

    let detail = store
        .reader
        .auto_improve_proposal_detail(ws, proj, staged.proposal_ids[0])
        .await
        .unwrap()
        .expect("staged proposal is readable");
    let patch = detail.patch_json.clone().expect("patch_json kept");
    let stored = [
        detail.summary.title.clone(),
        detail.rationale.clone(),
        detail.body_markdown.clone(),
        detail.evidence_json.to_string(),
        patch.to_string(),
    ];
    for text in &stored {
        assert!(!text.contains(secret), "stored proposal leaks: {text}");
        assert!(text.contains("[REDACTED:"), "expected a redaction: {text}");
    }
    // The patch stays structured JSON with its non-string values intact.
    assert_eq!(patch[0]["op"], "replace_section");
    assert_eq!(patch[0]["nested"]["list"][1], 7);
    assert!(patch[0]["nested"]["list"][2].is_null());
    // Approval checks the stored hash against the stored body: they must agree.
    let digest: [u8; 32] = sha2::Sha256::digest(detail.body_markdown.as_bytes()).into();
    assert_eq!(detail.body_sha256, digest);

    let ordinary = store
        .reader
        .auto_improve_proposal_detail(ws, proj, staged.proposal_ids[1])
        .await
        .unwrap()
        .expect("control proposal is readable");
    assert_eq!(ordinary.summary.title, control.title);
    assert_eq!(ordinary.rationale, control.rationale);
    assert_eq!(ordinary.body_markdown, control.body_markdown);

    let pending = store
        .reader
        .list_pending_auto_improve_reviews(Some((ws, proj)), 10)
        .await
        .unwrap();
    assert_eq!(pending.len(), 2);
    for review in &pending {
        assert!(!review.rationale.contains(secret));
        assert!(!review.body_markdown.contains(secret));
        assert!(!review.summary.title.contains(secret));
    }
}

/// Some secrets are recognisable only from a key and value together
/// (`"password": "…"`), which scrubbing each JSON string alone never shows
/// the sanitizer. Evidence and patch JSON must still come back redacted, with
/// their shape and ordinary entries intact. A body the scrub changed marks
/// its evidence, since an attached eval result hashed the unredacted body.
#[tokio::test]
async fn key_dependent_secrets_in_proposal_json_are_redacted() {
    let password = "hunter2hunter2";
    let api_key = "abcdefgh12345678";
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let leaky = NewAutoImproveProposal {
        body_markdown: format!("# Leaky\n\npassword={password}\n"),
        evidence_json: serde_json::json!([
            { "password": password, "page": "notes/a.md" },
            { "api_key": api_key, "eval_result": { "status": "success" } },
        ]),
        patch_json: Some(serde_json::json!([{
            "op": "replace_section",
            "nested": { "config": { "password": password, "api_key": api_key }, "n": 3 },
        }])),
        ..proposal("_rules/leaky.md", "unused")
    };
    let control = NewAutoImproveProposal {
        evidence_json: serde_json::json!([
            { "page": "notes/b.md", "excerpt": "ordinary words", "eval_result": { "status": "success" } },
        ]),
        ..proposal("_rules/control.md", "Ordinary")
    };
    let staged = store
        .writer
        .stage_auto_improve_run(run(ws, proj, vec![leaky, control.clone()]))
        .await
        .unwrap();

    let detail = store
        .reader
        .auto_improve_proposal_detail(ws, proj, staged.proposal_ids[0])
        .await
        .unwrap()
        .expect("staged proposal is readable");
    let evidence = detail.evidence_json.clone();
    let patch = detail.patch_json.clone().expect("patch_json kept");
    for text in [evidence.to_string(), patch.to_string()] {
        assert!(!text.contains(password), "stored JSON leaks: {text}");
        assert!(!text.contains(api_key), "stored JSON leaks: {text}");
    }
    assert!(
        evidence[0]["password"]
            .as_str()
            .unwrap()
            .starts_with("[REDACTED:")
    );
    assert_eq!(evidence[0]["page"], "notes/a.md");
    assert!(
        evidence[1]["api_key"]
            .as_str()
            .unwrap()
            .starts_with("[REDACTED:")
    );
    assert!(
        patch[0]["nested"]["config"]["password"]
            .as_str()
            .unwrap()
            .starts_with("[REDACTED:")
    );
    assert_eq!(patch[0]["nested"]["n"], 3);
    assert_eq!(patch[0]["op"], "replace_section");
    assert_eq!(evidence[1]["eval_result"]["body_redacted"], true);

    let ordinary = store
        .reader
        .auto_improve_proposal_detail(ws, proj, staged.proposal_ids[1])
        .await
        .unwrap()
        .expect("control proposal is readable");
    assert_eq!(ordinary.evidence_json, control.evidence_json);
}

/// The run row and the rejections built from model-rejected candidates are
/// model output too: rejections are read back into later review prompts. All
/// of it is scrubbed before it is stored, while ordinary text survives.
#[tokio::test]
async fn run_summary_warnings_and_rejections_are_scrubbed_before_they_are_stored() {
    let secret = concat!("ghp_", "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF");
    let password = "hunter2hunter2";
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let mut input = run(ws, proj, Vec::new());
    input.summary = Some(format!("summary {secret}"));
    input.warnings_json = serde_json::json!([format!("warning {secret}"), "plain warning"]);
    input.rejected_candidates_json = serde_json::json!([
        {
            "reason": format!("reason {secret}"),
            "summary": format!("summary {secret}"),
            "target_path": "_rules/x.md",
            "detail": { "password": password },
        },
        { "reason": "ordinary reason", "summary": "ordinary summary" },
    ]);
    store.writer.stage_auto_improve_run(input).await.unwrap();

    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    let (summary, warnings, rejected): (String, String, String) = conn
        .query_row(
            "SELECT summary, warnings_json, rejected_candidates_json FROM auto_improve_runs",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let mut stored = vec![summary, warnings.clone(), rejected];
    let mut statement = conn
        .prepare(
            "SELECT reason, summary, evidence_json FROM auto_improve_rejections ORDER BY reason",
        )
        .unwrap();
    let rejections: Vec<(String, String, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rejections.len(), 2);
    assert_eq!(rejections[0].0, "ordinary reason");
    assert_eq!(rejections[0].1, "ordinary summary");
    for (reason, summary, evidence) in &rejections {
        stored.extend([reason.clone(), summary.clone(), evidence.clone()]);
    }
    for text in &stored {
        assert!(!text.contains(secret), "stored run text leaks: {text}");
        assert!(!text.contains(password), "stored run text leaks: {text}");
    }
    assert!(warnings.contains("plain warning"), "{warnings}");
    assert!(
        rejections[1].0.contains("[REDACTED:"),
        "{:?}",
        rejections[1]
    );
    assert!(
        rejections[1].1.contains("[REDACTED:"),
        "{:?}",
        rejections[1]
    );
}
