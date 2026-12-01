//! Integration tests for [`ReaderPool::similar_existing_pages`].

use ai_memory_core::{NewPage, NewUser, PageId, PagePath, ProjectId, Tier, UserId, WorkspaceId};
use ai_memory_store::{AccessMode, GrantLevel, Store};

fn build_page(
    ws: WorkspaceId,
    proj: ProjectId,
    path: &str,
    title: &str,
    body: &str,
    expires_at: Option<&str>,
) -> NewPage {
    NewPage {
        workspace_id: ws,
        project_id: proj,
        path: PagePath::new(path).expect("valid path"),
        title: title.to_owned(),
        body: body.to_owned(),
        tier: Tier::Semantic,
        frontmatter_json: serde_json::json!({}),
        pinned: false,
        links: Vec::new(),
        author_id: None,
        expires_at: expires_at.and_then(ai_memory_core::parse_expires_at_instant),
        entities: Vec::new(),
        evidence: Vec::new(),
        trust_class: None,
    }
}

async fn create_user(store: &Store, username: &str) -> UserId {
    store
        .writer
        .create_human_user(
            NewUser {
                username: username.to_owned(),
                name: None,
                email: None,
            },
            ai_memory_core::UserRole::User,
            None,
            false,
        )
        .await
        .expect("create user")
}

#[tokio::test]
async fn similar_existing_pages_ranks_title_ahead_of_body_excludes_self_and_caps_at_limit() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = Store::open(tmp.path()).expect("store");
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .expect("ws");
    let proj = store
        .writer
        .get_or_create_project(ws, "app", None)
        .await
        .expect("proj");

    let title_hit_id = store
        .writer
        .upsert_page(build_page(
            ws,
            proj,
            "architecture/webhook-retries.md",
            "Webhook Retries",
            "Outbound HTTP delivery policy.",
            None,
        ))
        .await
        .expect("upsert title hit");

    let _body_hit_1 = store
        .writer
        .upsert_page(build_page(
            ws,
            proj,
            "notes/delivery-notes.md",
            "Delivery Notes",
            "Background worker notes mentioning webhook retries once amidst unrelated queue details and worker heartbeats.",
            None,
        ))
        .await
        .expect("upsert body hit 1");

    let _body_hit_2 = store
        .writer
        .upsert_page(build_page(
            ws,
            proj,
            "decisions/http-client.md",
            "HTTP Client Choice",
            "Selected reqwest; webhook retry handling lives in the dispatcher.",
            None,
        ))
        .await
        .expect("upsert body hit 2");

    let _body_hit_3 = store
        .writer
        .upsert_page(build_page(
            ws,
            proj,
            "gotchas/timeouts.md",
            "Socket Timeouts",
            "Long timeouts delay webhook retry scheduling.",
            None,
        ))
        .await
        .expect("upsert body hit 3");

    let self_id = store
        .writer
        .upsert_page(build_page(
            ws,
            proj,
            "notes/webhook-retry-policy.md",
            "Webhook Retry Policy",
            "Webhook retry policy with jitter.",
            None,
        ))
        .await
        .expect("upsert self");

    let hints = store
        .reader
        .similar_existing_pages(
            ws,
            proj,
            self_id,
            "notes/webhook-retry-policy.md",
            "Webhook Retry Policy",
            None,
            3,
        )
        .await
        .expect("similar_existing_pages");

    assert_eq!(hints.len(), 3, "must cap hints at limit=3");
    assert_eq!(
        hints[0].page_id, title_hit_id,
        "weighted BM25 (title=5.0, path=2.0, body=1.0) must rank title+path match first"
    );
    assert_eq!(hints[0].path, "architecture/webhook-retries.md");
    assert_eq!(hints[0].title, "Webhook Retries");
    assert!(
        hints[0].rank < hints[1].rank,
        "stronger match must have lower (more negative) BM25 rank: {:?}",
        hints
    );
    assert!(
        hints
            .iter()
            .all(|h| h.page_id != self_id && h.path != "notes/webhook-retry-policy.md"),
        "newly written page must never appear in its own similar_existing_pages"
    );

    // Degenerate / FTS-operator-heavy seeds must never error or match arbitrarily.
    let empty_limit = store
        .reader
        .similar_existing_pages(
            ws,
            proj,
            self_id,
            "notes/webhook-retry-policy.md",
            "Webhook Retry",
            None,
            0,
        )
        .await
        .expect("limit 0");
    assert!(empty_limit.is_empty());

    let syntax_only = store
        .reader
        .similar_existing_pages(
            ws,
            proj,
            self_id,
            "notes/webhook-retry-policy.md",
            "\"(\" OR AND NOT NEAR : * ---",
            None,
            3,
        )
        .await
        .expect("syntax-only seed must degrade cleanly");
    assert!(syntax_only.is_empty());
}

#[tokio::test]
async fn similar_existing_pages_excludes_superseded_expired_internal_and_respects_viewer_grants() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = Store::open(tmp.path()).expect("store");
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .expect("ws");
    let proj = store
        .writer
        .get_or_create_project(ws, "restricted-proj", None)
        .await
        .expect("proj");
    let other_proj = store
        .writer
        .get_or_create_project(ws, "sibling-proj", None)
        .await
        .expect("other_proj");

    store
        .writer
        .set_access_mode(proj, AccessMode::Restricted)
        .await
        .expect("restrict proj");

    let reader = create_user(&store, "reader").await;
    let outsider = create_user(&store, "outsider").await;
    store
        .writer
        .grant_memory(reader, proj, GrantLevel::Read, None)
        .await
        .expect("grant reader");

    // 1. Superseded version: v1 mentions "quasar circuit breaker", v2 replaces it completely.
    store
        .writer
        .upsert_page(build_page(
            ws,
            proj,
            "decisions/topic.md",
            "Quasar Circuit Breaker",
            "Quasar circuit breaker trip threshold.",
            None,
        ))
        .await
        .expect("v1");
    store
        .writer
        .upsert_page(build_page(
            ws,
            proj,
            "decisions/topic.md",
            "Database Vacuum Schedule",
            "Weekly SQLite incremental vacuum window.",
            None,
        ))
        .await
        .expect("v2 supersedes v1");

    // 2. Expired live page vs unexpired live page.
    store
        .writer
        .upsert_page(build_page(
            ws,
            proj,
            "notes/expired-quasar.md",
            "Quasar Circuit Breaker Old",
            "Quasar circuit breaker expired note.",
            Some("2020-01-01T00:00:00Z"),
        ))
        .await
        .expect("expired");
    let live_unexpired_id = store
        .writer
        .upsert_page(build_page(
            ws,
            proj,
            "xlint/active-quasar.md",
            "Quasar Circuit Breaker Guide",
            "Quasar circuit breaker active guide.",
            Some("2099-01-01T00:00:00Z"),
        ))
        .await
        .expect("unexpired in xlint/ (proves '_' in '_lint/*' is literal, not LIKE wildcard)");

    // 3. Internal / ephemeral namespaces in the same project: all must be excluded.
    for internal_path in [
        "sessions/01950000-0000-7000-8000-000000000001.md",
        "_lint/report.md",
        "_pending/auto-improve/prop-1.md",
        "_slots/focus.md",
        "_prompts/consolidation.md",
        "profile/coding-style.md",
    ] {
        store
            .writer
            .upsert_page(build_page(
                ws,
                proj,
                internal_path,
                "Quasar Circuit Breaker",
                "Quasar circuit breaker internal page.",
                None,
            ))
            .await
            .expect("internal page");
    }

    // 4. Foreign project in the same workspace: must never leak.
    store
        .writer
        .upsert_page(build_page(
            ws,
            other_proj,
            "architecture/quasar.md",
            "Quasar Circuit Breaker",
            "Quasar circuit breaker in sibling project.",
            None,
        ))
        .await
        .expect("foreign page");

    let new_id = PageId::new();

    // Ungranted DB viewer gets nothing on a restricted project.
    let outsider_hints = store
        .reader
        .similar_existing_pages(
            ws,
            proj,
            new_id,
            "notes/new-quasar.md",
            "Quasar Circuit Breaker",
            Some(outsider),
            5,
        )
        .await
        .expect("outsider query");
    assert!(
        outsider_hints.is_empty(),
        "ungranted viewer must not read hints from restricted project"
    );

    // Granted reader and root (`None`) see ONLY the single live, unexpired, non-internal page in `proj`.
    for viewer in [Some(reader), None] {
        let hints = store
            .reader
            .similar_existing_pages(
                ws,
                proj,
                new_id,
                "notes/new-quasar.md",
                "Quasar Circuit Breaker",
                viewer,
                5,
            )
            .await
            .expect("authorized query");
        assert_eq!(
            hints.len(),
            1,
            "only xlint/active-quasar.md should match for viewer={viewer:?}, got {hints:?}"
        );
        assert_eq!(hints[0].page_id, live_unexpired_id);
        assert_eq!(hints[0].path, "xlint/active-quasar.md");
    }
}

#[tokio::test]
async fn similar_existing_pages_avoids_directory_prefix_pollution_and_matches_cjk() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let store = Store::open(tmp.path()).expect("store");
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .expect("ws");
    let proj = store
        .writer
        .get_or_create_project(ws, "app", None)
        .await
        .expect("proj");

    store
        .writer
        .upsert_page(build_page(
            ws,
            proj,
            "notes/alpha.md",
            "Alpha",
            "Redis caching layer uses sliding TTL eviction.",
            None,
        ))
        .await
        .expect("alpha");

    let beta_id = store
        .writer
        .upsert_page(build_page(
            ws,
            proj,
            "notes/beta.md",
            "Beta",
            "Structured logging writes JSON events to stderr.",
            None,
        ))
        .await
        .expect("beta");

    let unrelated = store
        .reader
        .similar_existing_pages(
            ws,
            proj,
            beta_id,
            "notes/beta.md",
            "beta Structured logging writes JSON events to stderr",
            None,
            3,
        )
        .await
        .expect("unrelated notes");
    assert!(
        unrelated.is_empty(),
        "pages sharing only the notes/ directory prefix must not match: {unrelated:?}"
    );

    // CJK auxiliary index (`pages_cjk_fts`) coverage.
    let cjk_existing = store
        .writer
        .upsert_page(build_page(
            ws,
            proj,
            "architecture/token-refresh.md",
            "認証トークンの失効と更新",
            "リフレッシュトークンをローテーションする設計。",
            None,
        ))
        .await
        .expect("cjk existing");

    let cjk_hints = store
        .reader
        .similar_existing_pages(
            ws,
            proj,
            PageId::new(),
            "notes/auth-ja.md",
            "認証トークン 更新",
            None,
            3,
        )
        .await
        .expect("cjk hints");
    assert_eq!(cjk_hints.len(), 1);
    assert_eq!(cjk_hints[0].page_id, cjk_existing);
    assert_eq!(cjk_hints[0].path, "architecture/token-refresh.md");
}
