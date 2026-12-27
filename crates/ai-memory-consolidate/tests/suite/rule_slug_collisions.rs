//! Rule pages whose titles collide inside one batch keep separate pages
//! (#1943), and a page whose path carries a credential is renamed rather
//! than aborting its batch (#3279).

use std::sync::Arc;

use ai_memory_core::{
    ActorContext, AgentKind, NewObservation, NewSession, ObservationKind, PagePath, Sanitized,
    Sanitizer, SessionId, Tier,
};
use ai_memory_llm::{ChatRequest, ChatResponse, LlmProvider, LlmResult};
use ai_memory_store::Store;
use ai_memory_wiki::{Wiki, WritePageRequest};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::Consolidator;

/// Answers one fixed batch for every structured call, so the run is a
/// pure function of the scripted response.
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
        unreachable!("multi-page consolidation only uses structured completion")
    }
    async fn complete_structured_raw(&self, _: ChatRequest, _: Value) -> LlmResult<Value> {
        Ok(self.0.clone())
    }
}

/// Store + wiki + a seeded session, ready for a real (non-dry) batch run.
async fn fixture(tmp: &std::path::Path) -> (Store, Wiki, SessionId) {
    let store = Store::open(tmp).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let session = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: session,
            workspace_id: ws,
            project_id: proj,
            agent_kind: AgentKind::Codex,
            cwd: None,
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    let sanitizer = Sanitizer::builtin();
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
                title: "convention".to_string(),
                body: "set the deploy convention".to_string(),
                importance: 3,
                file_path: None,
                trust_class: None,
            },
            &sanitizer,
        ))
        .await
        .unwrap();
    let wiki = Wiki::new(tmp, store.writer.clone())
        .unwrap()
        .with_store_reader(store.reader.clone());
    (store, wiki, session)
}

fn rule_update(title: &str, body: &str, entities: &[&str]) -> Value {
    json!({
        "path": "notes/ignored-for-rules.md",
        "tier": "semantic",
        "kind": "rule",
        "title": title,
        "body_markdown": body,
        "tags": [],
        "entities": entities,
    })
}

/// The long-title pair from the #1943 report shape: two different rules
/// whose pure-ASCII titles truncate into one 60-char slug window, so only
/// the same-batch guard, not the fold-loss digest, can keep them apart.
const LONG_PREFIX: &str = "always gate deploys on the checklist that ships with the repository ";

/// Two different rules that slug to one path must both survive the batch
/// as live pages with their own links and entities, and a mixed-script
/// rule in the same batch takes its fold-loss digest. Re-running the same
/// batch lands on the same names (adversarial: before the fix the second
/// rule superseded the first at the shared path and was silently lost).
#[tokio::test]
async fn colliding_rule_batch_keeps_both_pages() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, session) = fixture(tmp.path()).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();

    // A real page for each rule's typed edge, so the relations resolve.
    let target = PagePath::new("gotchas/deploy-gate.md").unwrap();
    let target_id = wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: target.clone(),
            frontmatter: serde_json::json!({}),
            body: "The gate exists.".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("Deploy gate".into()),
            admission_ctx: None,
            author_id: None,
            actor: ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();

    let response = json!({
        "rationale": "two colliding rules plus one mixed-script rule",
        "updates": [
            {
                "path": "notes/ignored.md",
                "tier": "semantic",
                "kind": "rule",
                "title": format!("{LONG_PREFIX}alpha branch"),
                "body_markdown": "Rule for the alpha branch.",
                "tags": [],
                "entities": ["alpha", "checklist"],
                "relations": {"fixes": ["gotchas/deploy-gate.md"]},
            },
            {
                "path": "notes/ignored.md",
                "tier": "semantic",
                "kind": "rule",
                "title": format!("{LONG_PREFIX}beta branch"),
                "body_markdown": "Rule for the beta branch.",
                "tags": [],
                "entities": ["beta", "checklist"],
                "relations": {"causes": ["gotchas/deploy-gate.md"]},
            },
            rule_update("ACME 客户周报的格式与范围", "Rule for the report.", &["acme"]),
        ],
    });
    let consolidator = || {
        Consolidator::new(
            store.reader.clone(),
            store.writer.clone(),
            wiki.clone(),
            Arc::new(ScriptedLlm(response.clone())),
            ws,
            proj,
        )
    };

    let outcomes = consolidator()
        .consolidate_session_multi(session, false, ActorContext::anonymous(), None, None)
        .await
        .unwrap();
    assert_eq!(
        outcomes.len(),
        3,
        "every rule must be written, none dropped"
    );

    let mut rule_paths: Vec<&PagePath> = outcomes.iter().map(|o| &o.path).collect();
    rule_paths.sort_unstable();
    rule_paths.dedup();
    assert_eq!(
        rule_paths.len(),
        3,
        "colliding rules must not share a path: {:?}",
        outcomes.iter().map(|o| o.path.as_str()).collect::<Vec<_>>()
    );
    for outcome in &outcomes {
        assert!(outcome.path.as_str().starts_with("_rules/"));
        let stem = outcome
            .path
            .as_str()
            .trim_end_matches(".md")
            .rsplit('/')
            .next()
            .unwrap();
        let hex = &stem[stem.len() - 8..];
        assert!(
            stem[stem.len() - 9..].starts_with('-') && hex.chars().all(|c| c.is_ascii_hexdigit()),
            "each contested rule is named apart by an 8-hex digest: {}",
            outcome.path
        );
        outcome.path.ensure_portable().unwrap();
    }

    // Both long-titled rules live, each with its own title, entities and
    // typed link; the loss the fix prevents is one of them superseding
    // the other at the shared path.
    let mut ids = Vec::new();
    for (title, entities, link_type) in [
        (
            "always gate deploys on the checklist that ships with the repository alpha branch",
            "alpha",
            "fixes",
        ),
        (
            "always gate deploys on the checklist that ships with the repository beta branch",
            "beta",
            "causes",
        ),
    ] {
        let outcome = outcomes
            .iter()
            .find(|o| o.new_title == title)
            .unwrap_or_else(|| panic!("rule {title} must be one of the outcomes"));
        let stored = wiki.read_page(ws, proj, &outcome.path).unwrap();
        assert_eq!(stored.frontmatter["title"], title);
        assert_eq!(stored.frontmatter["entities"][0], entities);
        ids.push((outcome.page_id.unwrap(), link_type));
    }
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    for (page_id, link_type) in ids {
        let rows: Vec<String> = db
            .prepare("SELECT link_type FROM links WHERE from_page_id = ?1")
            .unwrap()
            .query_map([page_id.as_bytes()], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![link_type.to_string()],
            "page {page_id} keeps its own typed edge"
        );
        let linked: Vec<Vec<u8>> = db
            .prepare("SELECT to_page_id FROM links WHERE from_page_id = ?1")
            .unwrap()
            .query_map([page_id.as_bytes()], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(linked, vec![target_id.as_bytes().to_vec()]);
    }

    // Determinism: the same batch, re-consolidated, lands on the same
    // names instead of re-rolling which rule survives.
    let again = consolidator()
        .consolidate_session_multi(session, false, ActorContext::anonymous(), None, None)
        .await
        .unwrap();
    let mut first: Vec<&str> = outcomes.iter().map(|o| o.path.as_str()).collect();
    let mut second: Vec<&str> = again.iter().map(|o| o.path.as_str()).collect();
    first.sort_unstable();
    second.sort_unstable();
    assert_eq!(first, second);
}

/// Two updates for the same rule (the model restating one convention)
/// still share the plain slug and supersede each other on one page: the
/// guard must not fork a restatement into a digest-named duplicate
/// (control).
#[tokio::test]
async fn identical_rule_titles_still_share_one_page() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, session) = fixture(tmp.path()).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let response = json!({
        "rationale": "one rule restated",
        "updates": [
            rule_update("Deploy checklists first", "First statement.", &[]),
            rule_update("Deploy checklists first", "Restated statement.", &[]),
        ],
    });

    let outcomes = Consolidator::new(
        store.reader.clone(),
        store.writer.clone(),
        wiki.clone(),
        Arc::new(ScriptedLlm(response)),
        ws,
        proj,
    )
    .consolidate_session_multi(session, false, ActorContext::anonymous(), None, None)
    .await
    .unwrap();

    assert_eq!(outcomes.len(), 2);
    assert_eq!(
        outcomes[0].path, outcomes[1].path,
        "identical titles keep one shared path"
    );
    assert_eq!(
        outcomes[0].path.as_str(),
        "_rules/deploy-checklists-first.md",
        "a pure-ASCII restatement keeps its plain slug, digest-free"
    );
    let stored = wiki
        .read_page(ws, proj, &outcomes[0].path)
        .expect("the shared rule page exists");
    assert_eq!(stored.frontmatter["title"], "Deploy checklists first");
    assert!(
        stored.body.contains("Restated statement."),
        "the restatement supersedes in place instead of forking a page"
    );
    assert!(!stored.body.contains("First statement."));
}

/// The model proposes a readable `_rules/<slug>.md` for a rule; the M20
/// routing (or the collision rename) writes it under a different final
/// path. Wikilinks in sibling bodies that target the proposed path must
/// come out pointing at the final live page: same-project links are by
/// design allowed to dangle, so before the fix nothing ever repaired
/// them and the sibling linked at a page that never exists (the second
/// half of #1943). A link to a page whose path did not move stays
/// byte-identical (control).
#[tokio::test]
async fn sibling_links_to_a_rerouted_rule_are_rewritten() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, session) = fixture(tmp.path()).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let session_path = format!("sessions/{session}.md");
    let response = json!({
        "rationale": "one mixed-script rule, one colliding pair, one stable page",
        "updates": [
            {
                "path": "_rules/acme-client-weekly-report-format.md",
                "tier": "semantic",
                "kind": "rule",
                "title": "ACME 客户周报的格式与范围",
                "body_markdown": "Rule for the report.",
                "tags": [],
            },
            {
                "path": format!("_rules/{LONG_PREFIX}alpha branch.md"),
                "tier": "semantic",
                "kind": "rule",
                "title": format!("{LONG_PREFIX}alpha branch"),
                "body_markdown": "Rule for the alpha branch.",
                "tags": [],
            },
            {
                "path": format!("_rules/{LONG_PREFIX}beta branch.md"),
                "tier": "semantic",
                "kind": "rule",
                "title": format!("{LONG_PREFIX}beta branch"),
                "body_markdown": "Rule for the beta branch.",
                "tags": [],
            },
            {
                "path": "notes/context.md",
                "tier": "semantic",
                "kind": "fact",
                "title": "Context",
                "body_markdown": "Stable page.",
                "tags": [],
            },
            {
                "path": session_path,
                "tier": "episodic",
                "kind": "fact",
                "title": "Session narrative",
                "body_markdown": format!(
                    "Conventions set this session: the report rule \
                     [[_rules/acme-client-weekly-report-format]], the alpha gate \
                     [[_rules/{LONG_PREFIX}alpha branch]], and the context notes \
                     [[notes/context]]."
                ),
                "tags": [],
            },
        ],
    });

    let outcomes = Consolidator::new(
        store.reader.clone(),
        store.writer.clone(),
        wiki.clone(),
        Arc::new(ScriptedLlm(response)),
        ws,
        proj,
    )
    .consolidate_session_multi(session, false, ActorContext::anonymous(), None, None)
    .await
    .unwrap();
    assert_eq!(outcomes.len(), 5);

    let final_path = |title_prefix: &str| {
        outcomes
            .iter()
            .find(|o| o.new_title.starts_with(title_prefix))
            .unwrap_or_else(|| panic!("rule {title_prefix}… must be one of the outcomes"))
            .path
            .clone()
    };
    let report = final_path("ACME");
    let alpha = final_path(LONG_PREFIX);
    assert_ne!(
        report.as_str(),
        "_rules/acme-client-weekly-report-format.md"
    );
    assert_ne!(
        alpha.as_str(),
        format!("_rules/{LONG_PREFIX}alpha branch.md"),
        "the colliding pair is renamed apart"
    );
    // Every redirected target is a live page.
    for path in [&report, &alpha] {
        wiki.read_page(ws, proj, path)
            .unwrap_or_else(|e| panic!("{} must be live: {e}", path.as_str()));
    }

    let anchor = wiki
        .read_page(ws, proj, &PagePath::new(session_path).unwrap())
        .unwrap();
    assert!(
        anchor.body.contains(&format!("[[{}]]", report.as_str())),
        "the report link must point at the final path, not the proposal: {}",
        anchor.body
    );
    assert!(
        anchor.body.contains(&format!("[[{}]]", alpha.as_str())),
        "the alpha link must point at the collision-renamed path: {}",
        anchor.body
    );
    assert!(
        !anchor.body.contains("acme-client-weekly-report-format"),
        "the proposed path is gone from the body: {}",
        anchor.body
    );
    // Control: a link whose target did not move is copied byte-identically.
    assert!(
        anchor.body.contains("[[notes/context]]"),
        "an unmoved target keeps its wikilink untouched: {}",
        anchor.body
    );
    assert!(
        wiki.read_page(ws, proj, &PagePath::new("notes/context.md").unwrap())
            .is_ok(),
        "the stable page is live at its proposed path"
    );
}

/// Run one scripted rule batch and return the path each rule landed on.
async fn consolidate_rules(
    store: &Store,
    wiki: &Wiki,
    session: SessionId,
    rules: Vec<Value>,
) -> Vec<PagePath> {
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    Consolidator::new(
        store.reader.clone(),
        store.writer.clone(),
        wiki.clone(),
        Arc::new(ScriptedLlm(json!({"rationale": "rules", "updates": rules}))),
        ws,
        proj,
    )
    .consolidate_session_multi(session, false, ActorContext::anonymous(), None, None)
    .await
    .unwrap()
    .into_iter()
    .map(|o| o.path)
    .collect()
}

/// An upgrade must not fork a rule written before #1943. A mixed-script rule
/// then lived at the unsuffixed `_rules/acme.md`; its restatement keeps
/// updating that page instead of creating a second live copy at the new
/// digested path. A different title that folds to the same legacy slug (the
/// collision #1943 fixed) still takes its own digested page and leaves the
/// existing rule untouched.
#[tokio::test]
async fn restating_a_pre_digest_rule_keeps_its_legacy_path() {
    const TITLE: &str = "ACME 客户周报的格式与范围";
    // Where a brand-new rule with this title lands today.
    let fresh = TempDir::new().unwrap();
    let (fresh_store, fresh_wiki, fresh_session) = fixture(fresh.path()).await;
    let new_path = consolidate_rules(
        &fresh_store,
        &fresh_wiki,
        fresh_session,
        vec![rule_update(TITLE, "Rule for the report.", &[])],
    )
    .await
    .remove(0);
    let legacy = PagePath::new("_rules/acme.md").unwrap();
    assert_ne!(new_path, legacy, "the title is digested today");

    let tmp = TempDir::new().unwrap();
    let (store, wiki, session) = fixture(tmp.path()).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    wiki.write_page(WritePageRequest {
        workspace_id: ws,
        project_id: proj,
        path: legacy.clone(),
        frontmatter: json!({"title": TITLE, "kind": "rule", "consolidated": true}),
        body: "Old rule body.".into(),
        tier: Tier::Semantic,
        pinned: false,
        title: Some(TITLE.into()),
        admission_ctx: None,
        author_id: None,
        actor: ActorContext::anonymous(),
        evidence: Vec::new(),
        trust_class: None,
    })
    .await
    .unwrap();

    // Restatement (case and spacing differ): updates the legacy page.
    let paths = consolidate_rules(
        &store,
        &wiki,
        session,
        vec![rule_update(
            "acme  客户周报的格式与范围",
            "Restated rule body.",
            &[],
        )],
    )
    .await;
    assert_eq!(paths, vec![legacy.clone()]);
    assert_eq!(
        wiki.read_page(ws, proj, &legacy).unwrap().body.trim(),
        "Restated rule body."
    );
    assert!(
        wiki.read_page(ws, proj, &new_path).is_err(),
        "no second live copy at the digested path"
    );

    // A different title on the same legacy slug keeps the #1943 split.
    let paths = consolidate_rules(
        &store,
        &wiki,
        session,
        vec![rule_update("ACME 其他报告", "Other rule.", &[])],
    )
    .await;
    assert_eq!(paths.len(), 1);
    assert_ne!(paths[0], legacy);
    assert!(paths[0].as_str().starts_with("_rules/acme-"));
    assert_eq!(
        wiki.read_page(ws, proj, &legacy).unwrap().body.trim(),
        "Restated rule body.",
        "the existing rule is not overwritten by a different title"
    );
}

/// A model path carrying a credential would be refused by `apply_batch`,
/// aborting every page of the batch on every retry (#3279). The carrying
/// segment is renamed: the sibling page and the leaky page's content are both
/// written, and no stored path holds the key.
#[tokio::test]
async fn a_credential_path_in_a_batch_is_renamed_not_aborted() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, session) = fixture(tmp.path()).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let key = concat!("aim_", "FAKEfake0123456789FAKEfake0123456789FAKEf");
    let note = |path: String, body: &str| {
        json!({
            "path": path,
            "tier": "semantic",
            "kind": "fact",
            "title": body,
            "body_markdown": body,
            "tags": [],
            "entities": [],
        })
    };
    let response = json!({
        "rationale": "one credential path, one good",
        "updates": [
            note(format!("notes/{key}.md"), "leaky note"),
            note("notes/good.md".to_owned(), "good note"),
        ],
    });
    let outcomes = Consolidator::new(
        store.reader.clone(),
        store.writer.clone(),
        wiki.clone(),
        Arc::new(ScriptedLlm(response)),
        ws,
        proj,
    )
    .consolidate_session_multi(session, false, ActorContext::anonymous(), None, None)
    .await
    .expect("a credential path must not abort the batch");

    let paths: Vec<&str> = outcomes.iter().map(|o| o.path.as_str()).collect();
    assert!(paths.contains(&"notes/good.md"), "{paths:?}");
    let renamed = paths
        .iter()
        .find(|p| p.starts_with("notes/redacted-"))
        .expect("the leaky page is written under a renamed path");
    let stored = wiki
        .read_page(ws, proj, &PagePath::new(*renamed).unwrap())
        .unwrap();
    assert!(stored.body.contains("leaky note"));
    let listed: Vec<String> = store
        .reader
        .list_pages("default", "scratch")
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.path)
        .collect();
    assert!(listed.iter().all(|p| !p.contains(key)), "{listed:?}");
}

/// The rename happens before the pinned-page guard, so the guard sees the
/// page the write would land on: a pinned renamed page is not overwritten
/// when the same output is consolidated again (#3279).
#[tokio::test]
async fn a_pinned_renamed_page_is_not_overwritten() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, session) = fixture(tmp.path()).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let key = concat!("aim_", "FAKEfake0123456789FAKEfake0123456789FAKEf");
    let consolidator = |body: &'static str| {
        let response = json!({
            "rationale": "r",
            "updates": [{
                "path": format!("notes/{key}.md"),
                "tier": "semantic",
                "kind": "fact",
                "title": "Leaky note",
                "body_markdown": body,
                "tags": [],
                "entities": [],
            }],
        });
        Consolidator::new(
            store.reader.clone(),
            store.writer.clone(),
            wiki.clone(),
            Arc::new(ScriptedLlm(response)),
            ws,
            proj,
        )
    };
    let first = consolidator("first body")
        .consolidate_session_multi(session, false, ActorContext::anonymous(), None, None)
        .await
        .unwrap();
    let renamed = first[0].path.clone();
    assert!(
        renamed.as_str().starts_with("notes/redacted-"),
        "{renamed:?}"
    );
    wiki.write_page(WritePageRequest {
        workspace_id: ws,
        project_id: proj,
        path: renamed.clone(),
        frontmatter: json!({}),
        body: "operator pinned body".into(),
        tier: Tier::Semantic,
        pinned: true,
        title: Some("Leaky note".into()),
        admission_ctx: None,
        author_id: None,
        actor: ActorContext::anonymous(),
        evidence: Vec::new(),
        trust_class: None,
    })
    .await
    .unwrap();

    consolidator("second body")
        .consolidate_session_multi(session, false, ActorContext::anonymous(), None, None)
        .await
        .unwrap();
    let stored = wiki.read_page(ws, proj, &renamed).unwrap();
    assert!(
        stored.body.contains("operator pinned body"),
        "{}",
        stored.body
    );
}

/// Two pages with one title but different credential paths in one batch
/// are both stored: the renamed names come from title and body, never the
/// secret, and the same output lands on the same names again (#3279).
#[tokio::test]
async fn same_titled_credential_paths_keep_both_pages() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, session) = fixture(tmp.path()).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let note = |path: String, body: &str| {
        json!({
            "path": path,
            "tier": "semantic",
            "kind": "fact",
            "title": "",
            "body_markdown": body,
            "tags": [],
            "entities": [],
        })
    };
    let response = json!({
        "rationale": "r",
        "updates": [
            note(
                format!("notes/{}.md", concat!("aim_", "FAKEfake0123456789FAKEfake0123456789FAKEf")),
                "first body",
            ),
            note(
                format!("notes/{}.md", concat!("aim_", "FAKEfake9876543210FAKEfake9876543210FAKEf")),
                "second body",
            ),
        ],
    });
    let run = || {
        Consolidator::new(
            store.reader.clone(),
            store.writer.clone(),
            wiki.clone(),
            Arc::new(ScriptedLlm(response.clone())),
            ws,
            proj,
        )
    };
    let paths = |outcomes: &[crate::ConsolidationOutcome]| {
        let mut paths: Vec<String> = outcomes
            .iter()
            .map(|o| o.path.as_str().to_owned())
            .collect();
        paths.sort();
        paths
    };
    let first = run()
        .consolidate_session_multi(session, false, ActorContext::anonymous(), None, None)
        .await
        .unwrap();
    let first = paths(&first);
    assert_eq!(first.len(), 2);
    assert_ne!(first[0], first[1], "titleless pages must not share a name");
    let mut bodies: Vec<String> = first
        .iter()
        .map(|p| {
            wiki.read_page(ws, proj, &PagePath::new(p.as_str()).unwrap())
                .unwrap()
                .body
        })
        .collect();
    bodies.sort();
    assert!(bodies[0].contains("first body") && bodies[1].contains("second body"));
    let again = run()
        .consolidate_session_multi(session, false, ActorContext::anonymous(), None, None)
        .await
        .unwrap();
    assert_eq!(first, paths(&again));
}

/// A rule's path is slugged from its title, so a secret in the title must
/// not reach the path or the collision digest (#3279).
#[tokio::test]
async fn a_secret_in_a_rule_title_stays_out_of_its_path() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, session) = fixture(tmp.path()).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let aws = concat!("AKIA", "FAKEFAKE01234567");
    let response = json!({
        "rationale": "r",
        "updates": [
            rule_update("Staging DB_PASSWORD=hunter22", "Rule one.", &[]),
            rule_update(&format!("Rotate {aws}"), "Rule two.", &[]),
            rule_update(&format!("{LONG_PREFIX}DB_PASSWORD=hunter22 one"), "Three.", &[]),
            rule_update(&format!("{LONG_PREFIX}DB_PASSWORD=hunter22 two"), "Four.", &[]),
        ],
    });
    let outcomes = Consolidator::new(
        store.reader.clone(),
        store.writer.clone(),
        wiki.clone(),
        Arc::new(ScriptedLlm(response)),
        ws,
        proj,
    )
    .consolidate_session_multi(session, false, ActorContext::anonymous(), None, None)
    .await
    .unwrap();
    assert_eq!(outcomes.len(), 4);
    for outcome in &outcomes {
        let path = outcome.path.as_str().to_ascii_lowercase();
        assert!(path.starts_with("_rules/"), "{path}");
        assert!(!path.contains("hunter22"), "{path}");
        assert!(!path.contains(&aws.to_ascii_lowercase()), "{path}");
    }
}

/// Issue #3304 item 5: `keep_legacy_rule_path` must derive the pre-#1943 rule
/// path and collision key from the scrubbed title, never switching to a raw
/// secret path on disk while still updating legitimate legacy rules.
#[tokio::test]
async fn keep_legacy_rule_path_uses_the_scrubbed_title() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, session) = fixture(tmp.path()).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let aws = concat!("AKIA", "FAKEFAKE01234567");
    let raw_secret_title = format!("Rotate {aws} 密钥");
    let raw_legacy =
        PagePath::new(format!("_rules/rotate-{}.md", aws.to_ascii_lowercase())).unwrap();
    // Simulate a pre-existing legacy page on disk at the raw-title slug with
    // the raw title in frontmatter: `keep_legacy_rule_path` must never look up
    // or switch to it when consolidating the secret-bearing title.
    let raw_disk_path = tmp
        .path()
        .join("wiki")
        .join(ws.to_string())
        .join(proj.to_string())
        .join(raw_legacy.as_str());
    std::fs::create_dir_all(raw_disk_path.parent().unwrap()).unwrap();
    std::fs::write(
        &raw_disk_path,
        format!("---\ntitle: \"{raw_secret_title}\"\nkind: rule\n---\nOld raw body.\n"),
    )
    .unwrap();

    // Legitimate control: an ordinary pre-#1943 mixed-script rule on disk
    // continues to update at its legacy path.
    const ORDINARY_TITLE: &str = "ACME 客户周报的格式与范围";
    let ordinary_legacy = PagePath::new("_rules/acme.md").unwrap();
    wiki.write_page(WritePageRequest {
        workspace_id: ws,
        project_id: proj,
        path: ordinary_legacy.clone(),
        frontmatter: json!({"title": ORDINARY_TITLE, "kind": "rule", "consolidated": true}),
        body: "Old ordinary body.".into(),
        tier: Tier::Semantic,
        pinned: false,
        title: Some(ORDINARY_TITLE.into()),
        admission_ctx: None,
        author_id: None,
        actor: ActorContext::anonymous(),
        evidence: Vec::new(),
        trust_class: None,
    })
    .await
    .unwrap();

    // Positive control for scrubbed legacy page: a pre-#1943 page written via
    // normal scrubbing at `_rules/rotate-redacted-aws-key.md` is still matched
    // when its title is restated with a different AWS key.
    let scrubbed_legacy = PagePath::new("_rules/rotate-redacted-aws-key.md").unwrap();
    wiki.write_page(WritePageRequest {
        workspace_id: ws,
        project_id: proj,
        path: scrubbed_legacy.clone(),
        frontmatter: json!({
            "title": "Rotate [REDACTED:aws_key] 规则",
            "kind": "rule",
            "consolidated": true,
        }),
        body: "Old scrubbed rule body.".into(),
        tier: Tier::Semantic,
        pinned: false,
        title: Some("Rotate [REDACTED:aws_key] 规则".into()),
        admission_ctx: None,
        author_id: None,
        actor: ActorContext::anonymous(),
        evidence: Vec::new(),
        trust_class: None,
    })
    .await
    .unwrap();

    let paths = consolidate_rules(
        &store,
        &wiki,
        session,
        vec![
            rule_update(&raw_secret_title, "New secret rule body.", &[]),
            rule_update(ORDINARY_TITLE, "New ordinary body.", &[]),
            rule_update(
                &format!("Rotate {aws} 规则"),
                "New scrubbed rule body.",
                &[],
            ),
        ],
    )
    .await;
    assert_eq!(paths.len(), 3);
    assert_ne!(
        paths[0], raw_legacy,
        "keep_legacy_rule_path must not switch to a raw secret path on disk"
    );
    assert!(
        !paths[0]
            .as_str()
            .to_ascii_lowercase()
            .contains(&aws.to_ascii_lowercase()),
        "secret leaked into rule path: {}",
        paths[0]
    );
    assert_eq!(
        std::fs::read_to_string(&raw_disk_path).unwrap(),
        format!("---\ntitle: \"{raw_secret_title}\"\nkind: rule\n---\nOld raw body.\n"),
        "the raw-secret file on disk must not be overwritten"
    );
    assert_eq!(paths[1], ordinary_legacy);
    assert_eq!(
        wiki.read_page(ws, proj, &ordinary_legacy)
            .unwrap()
            .body
            .trim(),
        "New ordinary body."
    );
    assert_eq!(paths[2], scrubbed_legacy);
    assert_eq!(
        wiki.read_page(ws, proj, &scrubbed_legacy)
            .unwrap()
            .body
            .trim(),
        "New scrubbed rule body."
    );
}

/// Non-rule consolidation paths with JSON-escaped or ANSI-separated
/// credentials must be renamed before `slugify_page_path` rewrites `\` and
/// control characters into `-` and leaks the key tail into the filename
/// (#3304).
#[tokio::test]
async fn json_escaped_and_ansi_credential_paths_in_a_batch_are_renamed() {
    let tmp = TempDir::new().unwrap();
    let (store, wiki, session) = fixture(tmp.path()).await;
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch", None)
        .await
        .unwrap();
    let aim_tail = "FAKEfake0123456789FAKEfake0123456789FAKEf";
    let ghp_tail = "01234567890123456789";
    let aws = concat!("AKIA", "FAKEFAKE01234567");
    let note = |path: String, title: &str, body: &str| {
        json!({
            "path": path,
            "tier": "semantic",
            "kind": "fact",
            "title": title,
            "body_markdown": body,
            "tags": [],
            "entities": [],
        })
    };
    let response = json!({
        "rationale": "escaped and ansi credential paths plus clean sibling",
        "updates": [
            note(format!(r"concepts/a\u0069m_{aim_tail}.md"), "Aim note", "aim body"),
            note(format!(r"concepts/ghp\u005f{ghp_tail}.md"), "Ghp note", "ghp body"),
            note(format!("concepts/word\x1b[31m{aws}.md"), "Aws note", "aws body"),
            note("concepts/good.md".to_owned(), "Good note", "good body"),
        ],
    });
    let outcomes = Consolidator::new(
        store.reader.clone(),
        store.writer.clone(),
        wiki.clone(),
        Arc::new(ScriptedLlm(response)),
        ws,
        proj,
    )
    .consolidate_session_multi(session, false, ActorContext::anonymous(), None, None)
    .await
    .expect("escaped and ansi credential paths must be renamed, not abort the batch");

    let paths: Vec<&str> = outcomes.iter().map(|o| o.path.as_str()).collect();
    assert_eq!(paths.len(), 4, "{paths:?}");
    assert!(paths.contains(&"concepts/good.md"), "{paths:?}");
    let renamed: Vec<&&str> = paths
        .iter()
        .filter(|p| p.starts_with("concepts/redacted-"))
        .collect();
    assert_eq!(renamed.len(), 3, "{paths:?}");
    for secret in [aim_tail, ghp_tail, aws] {
        assert!(
            paths.iter().all(|p| !p.contains(secret)),
            "secret tail {secret} leaked into consolidated path: {paths:?}"
        );
    }
}
