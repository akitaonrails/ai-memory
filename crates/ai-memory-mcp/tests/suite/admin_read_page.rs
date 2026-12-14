//! Integration tests for `GET /admin/read-page`, focused on the DB-backed
//! fallback: when the on-disk markdown file is missing (index ahead of disk),
//! the handler serves the store's faithful copy instead of 404ing
//! (gotchas/read-page-by-query-misses), while real parse errors still surface.

use super::common::{get, post};
use ai_memory_core::{NewPage, PagePath, Tier};
use ai_memory_mcp::AdminState;
use ai_memory_store::{DecayParams, Store};
use ai_memory_wiki::{Wiki, WritePageRequest};
use axum::http::StatusCode;
use tempfile::TempDir;

async fn make_state(tmp: &TempDir) -> (AdminState, Store) {
    let store = Store::open(tmp.path()).unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
    let db_path = store.db_path().to_path_buf();
    let state = AdminState {
        compact_jobs: Default::default(),
        ingest_metrics: std::sync::Arc::new(ai_memory_core::IngestMetrics::default()),
        mcp_metrics: std::sync::Arc::new(ai_memory_mcp::McpMetrics::default()),
        writer: store.writer.clone(),
        reader: store.reader.clone(),
        wiki,
        llm_providers: ai_memory_llm::LlmProviders {
            default: None,
            overrides: Default::default(),
        },
        auto_improve_require_approval: false,
        auto_improve_require_approval_prefixes: Vec::new(),
        auto_improve_review_config: Default::default(),
        embedder: None,
        provider_health: ai_memory_llm::ProviderHealth::default(),
        decay_params: DecayParams::default(),
        contradiction_band_min: ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
        contradiction_band_max: ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
        data_dir: tmp.path().to_path_buf(),
        db_path,
        bind: "127.0.0.1:49374".to_string(),
        home_dir: None,
        bootstrap_gate: ai_memory_mcp::BootstrapGate::default(),
        token_pepper: None,
        active_project: ai_memory_core::ActiveProject::new(),
        scope_invalidator: None,
        trusted_proxy_identity: false,
    };
    (state, store)
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

#[cfg(unix)]
fn symlink(target: &std::path::Path, link: &std::path::Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// A page present in the store but NOT on disk (the index is ahead of the
/// filesystem) is still served — from the DB copy — rather than 404ing.
#[tokio::test]
async fn read_page_falls_back_to_db_when_file_missing() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;

    // Seed straight through the store writer: this writes the DB row + FTS
    // index but NEVER touches disk, so the on-disk read will fail.
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch".to_string(), None)
        .await
        .unwrap();
    store
        .writer
        .upsert_page(NewPage {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new("notes/db-only.md").unwrap(),
            title: "DB Only".to_string(),
            body: "this body lives only in the database".to_string(),
            tier: Tier::Semantic,
            frontmatter_json: serde_json::json!({"title": "DB Only"}),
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

    let resp = get(
        state,
        "/admin/read-page?workspace=default&project=scratch&path=notes%2Fdb-only.md",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "must serve from DB fallback");
    let body = body_json(resp).await;
    assert_eq!(
        body["body"].as_str().unwrap_or(""),
        "this body lives only in the database",
        "{body}"
    );
    assert_eq!(body["title"], "DB Only", "{body}");
    assert_eq!(body["served_from"], "db-fallback", "{body}");
}

/// Sanity: a page written through the wiki (disk + index) is served from disk
/// and reads back its body. Guards the happy path the fallback wraps.
#[tokio::test]
async fn read_page_serves_on_disk_page() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch".to_string(), None)
        .await
        .unwrap();
    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new("notes/on-disk.md").unwrap(),
            frontmatter: serde_json::json!({"title": "On Disk"}),
            body: "written to disk via the wiki".to_string(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("On Disk".into()),
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();

    let resp = get(
        state,
        "/admin/read-page?workspace=default&project=scratch&path=notes%2Fon-disk.md",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body["body"].as_str().unwrap_or(""),
        "written to disk via the wiki",
        "{body}"
    );
    assert!(body.get("served_from").is_none(), "{body}");
}

#[cfg(unix)]
#[tokio::test]
async fn read_page_does_not_db_fallback_through_a_symlink() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch".to_string(), None)
        .await
        .unwrap();
    let path = PagePath::new("notes/linked.md").unwrap();
    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: path.clone(),
            frontmatter: serde_json::json!({"title": "Stored Copy"}),
            body: "database fallback must stay hidden".to_string(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("Stored Copy".into()),
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
    let outside = TempDir::new().unwrap();
    let canary = outside.path().join("page.md");
    std::fs::write(&canary, "outside canary").unwrap();
    let abs = state.wiki.abs_path(ws, proj, &path);
    std::fs::remove_file(&abs).unwrap();
    symlink(&canary, &abs);

    let resp = get(
        state,
        "/admin/read-page?workspace=default&project=scratch&path=notes%2Flinked.md",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = body_json(resp).await;
    assert!(body["error"].as_str().unwrap_or("").contains("confinement"));
    assert!(body.get("served_from").is_none(), "{body}");
}

/// A malformed markdown source must not be hidden by the DB fallback. The disk
/// file is the source of truth; parse errors need to be visible to operators.
#[tokio::test]
async fn read_page_does_not_fall_back_when_disk_frontmatter_is_malformed() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch".to_string(), None)
        .await
        .unwrap();
    let path = PagePath::new("notes/malformed.md").unwrap();
    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: path.clone(),
            frontmatter: serde_json::json!({"title": "Stored Copy"}),
            body: "stored copy must not mask a malformed disk file".to_string(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("Stored Copy".into()),
            admission_ctx: None,
            author_id: None,
            actor: ai_memory_core::ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();

    let abs = state.wiki.abs_path(ws, proj, &path);
    std::fs::write(
        &abs,
        "---\ntitle: [unterminated\n---\nmalformed disk body\n",
    )
    .unwrap();

    let resp = get(
        state,
        "/admin/read-page?workspace=default&project=scratch&path=notes%2Fmalformed.md",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = body_json(resp).await;
    assert!(
        body["error"]
            .as_str()
            .unwrap_or("")
            .contains("frontmatter yaml"),
        "{body}"
    );
    assert!(body.get("served_from").is_none(), "{body}");
}

/// A genuinely-absent page (no DB row, no file) still 404s — the fallback
/// must not mask a real miss.
/// `POST /admin/delete-page` reports whether a page actually existed. It used
/// to answer `deleted: true` for any path, so `ai-memory profile forget`
/// printed "Forgot …" after removing nothing (the path was absent — often
/// because the `.md`-less form the digest uses did not resolve). A delete of
/// an absent path now reports `deleted: false`; removing a real page reports
/// `deleted: true` (#2181).
#[tokio::test]
async fn delete_page_reports_whether_the_page_existed() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch".to_string(), None)
        .await
        .unwrap();

    let absent = post(
        state.clone(),
        "/admin/delete-page",
        serde_json::json!({
            "workspace": "default",
            "project": "scratch",
            "path": "profile/workflow/never-push.md",
        }),
    )
    .await;
    assert_eq!(absent.status(), StatusCode::OK);
    assert_eq!(
        body_json(absent).await["deleted"],
        serde_json::json!(false),
        "deleting an absent page must report that nothing was removed"
    );

    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new("profile/workflow/never-push.md").unwrap(),
            frontmatter: serde_json::json!({}),
            body: "Never push.".to_string(),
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

    let removed = post(
        state,
        "/admin/delete-page",
        serde_json::json!({
            "workspace": "default",
            "project": "scratch",
            "path": "profile/workflow/never-push.md",
        }),
    )
    .await;
    assert_eq!(removed.status(), StatusCode::OK);
    assert_eq!(
        body_json(removed).await["deleted"],
        serde_json::json!(true),
        "removing a real page must report it was deleted"
    );
}

#[tokio::test]
async fn read_page_404_when_truly_absent() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    // Create the workspace/project so resolution succeeds but the page does not.
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    store
        .writer
        .get_or_create_project(ws, "scratch".to_string(), None)
        .await
        .unwrap();

    let resp = get(
        state,
        "/admin/read-page?workspace=default&project=scratch&path=notes%2Fnope.md",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn read_page_missing_scope_does_not_create_workspace_or_project() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;

    let resp = get(
        state,
        "/admin/read-page?workspace=missing&project=ghost&path=notes%2Fnope.md",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let missing_ws = store
        .reader
        .find_workspace("missing".to_string())
        .await
        .unwrap();
    assert!(
        missing_ws.is_none(),
        "read-page must not create a missing workspace"
    );
}

/// An expired page is still served by its exact path, but the response says
/// so: search and the listings leave such a page out, and `read-page` shows
/// the flag. A live page's response has no `expired` key.
#[tokio::test]
async fn read_page_marks_an_expired_page() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch".to_string(), None)
        .await
        .unwrap();
    for (path, expires_at) in [
        ("notes/dated.md", "2000-01-01"),
        ("notes/later.md", "2999-01-01"),
    ] {
        state
            .wiki
            .write_page(WritePageRequest {
                workspace_id: ws,
                project_id: proj,
                path: PagePath::new(path).unwrap(),
                frontmatter: serde_json::json!({"title": "Dated", "expires_at": expires_at}),
                body: "dated body".to_string(),
                tier: Tier::Semantic,
                pinned: false,
                title: Some("Dated".into()),
                admission_ctx: None,
                author_id: None,
                actor: ai_memory_core::ActorContext::anonymous(),
                evidence: Vec::new(),
                trust_class: None,
            })
            .await
            .unwrap();
    }
    // The DB fallback annotates too: an expired row with no file behind it.
    let a_minute_ago = jiff::Timestamp::now().as_second() - 60;
    store
        .writer
        .upsert_page(NewPage {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new("notes/db-only-dated.md").unwrap(),
            title: "DB Only Dated".to_string(),
            body: "fallback body".to_string(),
            tier: Tier::Semantic,
            frontmatter_json: serde_json::json!({"title": "DB Only Dated"}),
            pinned: false,
            links: Vec::new(),
            author_id: None,
            expires_at: Some(jiff::Timestamp::from_second(a_minute_ago).unwrap()),
            entities: Vec::new(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();

    for (path, expired) in [
        ("notes%2Fdated.md", true),
        ("notes%2Flater.md", false),
        ("notes%2Fdb-only-dated.md", true),
    ] {
        let resp = get(
            state.clone(),
            &format!("/admin/read-page?workspace=default&project=scratch&path={path}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        let body = body_json(resp).await;
        assert!(
            body["body"].as_str().is_some_and(|text| !text.is_empty()),
            "{body}"
        );
        assert_eq!(
            body.get("expired").and_then(serde_json::Value::as_bool),
            expired.then_some(true),
            "{path}: {body}"
        );
    }
}

/// #2889: `/admin/read-page` titles a page the way `memory_read_page` does.
/// A blank frontmatter `title` (#599's page shape) reads back as the H1 from
/// both the disk copy and the database fallback, not as `""`.
#[tokio::test]
async fn read_page_derives_a_blank_title_from_the_heading_on_both_branches() {
    let tmp = TempDir::new().unwrap();
    let (state, store) = make_state(&tmp).await;
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "scratch".to_string(), None)
        .await
        .unwrap();
    store
        .writer
        .upsert_page(NewPage {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new("notes/db-blank.md").unwrap(),
            title: "Real Heading".to_string(),
            body: "# Real Heading\n\nbody".to_string(),
            tier: Tier::Semantic,
            frontmatter_json: serde_json::json!({"title": ""}),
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
    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id: ws,
            project_id: proj,
            path: PagePath::new("notes/disk-blank.md").unwrap(),
            frontmatter: serde_json::json!({"title": ""}),
            body: "# Real Heading\n\nbody".to_string(),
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

    for (path, served_from) in [
        ("notes%2Fdb-blank.md", serde_json::json!("db-fallback")),
        ("notes%2Fdisk-blank.md", serde_json::Value::Null),
    ] {
        let resp = get(
            state.clone(),
            &format!("/admin/read-page?workspace=default&project=scratch&path={path}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        let body = body_json(resp).await;
        assert_eq!(body["served_from"], served_from, "{body}");
        assert_eq!(body["title"], "Real Heading", "{body}");
    }
}
