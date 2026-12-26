//! `POST /admin/redact/preview`: where a credential is stored, without
//! printing it or changing anything.

use ai_memory_core::{
    ActorContext, AuthLevel, NewUser, PagePath, Sanitizer, Tier, UserRole, sanitize::SanitizeConfig,
};
use ai_memory_mcp::AdminState;
use ai_memory_wiki::WritePageRequest;
use axum::http::StatusCode;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::admin_write_page::{body_json, make_state, post_json, post_json_as};

const NOTE: &str = "Run git credential = keychain helper before pushing.";
const PREVIEW: &str = "/admin/redact/preview";

async fn write(state: &AdminState, path: &str, body: &str, allow: &[&str]) {
    let resp = post_json_as(
        state.clone(),
        AuthLevel::Root,
        "/admin/write-page",
        json!({
            "workspace": "default", "project": "scratch", "path": path,
            "body": body, "allow_text": allow,
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
}

async fn preview(state: &AdminState, request: Value) -> Value {
    let resp = post_json(state.clone(), PREVIEW, request).await;
    assert_eq!(resp.status(), StatusCode::OK);
    body_json(resp).await
}

fn pages(findings: &Value) -> Vec<&str> {
    findings["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|page| page["path"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn rescrub_skips_allow_text_pages_until_a_normal_write_replaces_them() {
    let tmp = TempDir::new().unwrap();
    let state = make_state(&tmp).await;
    write(
        &state,
        "notes/reviewed.md",
        NOTE,
        &["credential = keychain"],
    )
    .await;

    let findings = preview(&state, json!({"rescrub": true})).await;
    assert_eq!(pages(&findings), Vec::<&str>::new(), "{findings}");
    assert_eq!(findings["reviewed_pages_skipped"], 1, "{findings}");

    // A known value is listed even where a review kept it.
    let findings = preview(&state, json!({"value": "credential = keychain"})).await;
    assert_eq!(pages(&findings), ["notes/reviewed.md"], "{findings}");

    // Text a later write did not review is not covered by the old review.
    write(&state, "notes/other.md", NOTE, &[]).await;
    let db = rusqlite::Connection::open(&state.db_path).unwrap();
    db.execute(
        "UPDATE pages SET body = body || ' changed' WHERE path = 'notes/reviewed.md'",
        [],
    )
    .unwrap();
    let findings = preview(&state, json!({"rescrub": true})).await;
    assert_eq!(pages(&findings), ["notes/reviewed.md"], "{findings}");
    assert_eq!(findings["reviewed_pages_skipped"], 0, "{findings}");
}

#[tokio::test]
async fn a_review_covers_only_the_page_its_checkpoint_names() {
    let tmp = TempDir::new().unwrap();
    let mut state = make_state(&tmp).await;
    // Written without a checkpoint, so the reviewed write's commit carries it.
    let workspace_id = state
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let project_id = state
        .writer
        .get_or_create_project(workspace_id, "scratch", None)
        .await
        .unwrap();
    state
        .wiki
        .write_page(WritePageRequest {
            workspace_id,
            project_id,
            path: PagePath::new("notes/a.md").unwrap(),
            frontmatter: Value::Null,
            body: "CANARY-111111".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: None,
            admission_ctx: None,
            author_id: None,
            actor: ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
    write(
        &state,
        "notes/reviewed.md",
        NOTE,
        &["credential = keychain"],
    )
    .await;
    state.wiki = state.wiki.clone().with_sanitizer(
        Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec!["CANARY-[0-9]{6}".into()],
            allowlist: Vec::new(),
        })
        .unwrap(),
    );

    let findings = preview(&state, json!({"rescrub": true})).await;

    assert_eq!(pages(&findings), ["notes/a.md"], "{findings}");
}

#[tokio::test]
async fn rescrub_applies_the_configured_allowlist_and_extra_patterns() {
    let tmp = TempDir::new().unwrap();
    let mut state = make_state(&tmp).await;
    write(&state, "notes/a.md", "CANARY-000000", &[]).await;
    write(&state, "notes/b.md", "CANARY-123456", &[]).await;
    state.wiki = state.wiki.clone().with_sanitizer(
        Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec!["CANARY-[0-9]{6}".into()],
            allowlist: vec!["CANARY-000000".into()],
        })
        .unwrap(),
    );

    let findings = preview(&state, json!({"rescrub": true})).await;

    assert_eq!(pages(&findings), ["notes/b.md"], "{findings}");
}

#[tokio::test]
async fn preview_never_returns_the_value_and_writes_nothing() {
    let tmp = TempDir::new().unwrap();
    let state = make_state(&tmp).await;
    let secret = "leaked-pass-4242";
    write(
        &state,
        &format!("notes/{secret}.md"),
        &format!("the password is {secret}"),
        &[],
    )
    .await;
    let db = rusqlite::Connection::open(&state.db_path).unwrap();
    let data_version = || -> i64 {
        db.query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap()
    };
    let before = data_version();

    let findings = preview(&state, json!({"value": secret})).await;

    assert_eq!(findings["tables"]["pages"], 1, "{findings}");
    assert!(!findings.to_string().contains(secret), "{findings}");
    assert_eq!(data_version(), before, "the preview must not write");
}

#[tokio::test]
async fn preview_is_root_only_once_the_server_has_users() {
    let tmp = TempDir::new().unwrap();
    let state = make_state(&tmp).await;
    state
        .writer
        .create_human_user(
            NewUser {
                username: "alice".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();

    for (level, expected) in [
        (AuthLevel::Anonymous, StatusCode::UNAUTHORIZED),
        (AuthLevel::User, StatusCode::FORBIDDEN),
        (AuthLevel::Root, StatusCode::OK),
    ] {
        let resp = post_json_as(state.clone(), level, PREVIEW, json!({"rescrub": true})).await;
        assert_eq!(resp.status(), expected, "{level:?}");
    }
}

#[tokio::test]
async fn preview_refuses_anything_but_exactly_one_usable_mode() {
    let tmp = TempDir::new().unwrap();
    let state = make_state(&tmp).await;
    for request in [
        json!({}),
        json!({"rescrub": false}),
        json!({"rescrub": true, "value": "abcdef"}),
        json!({"value": "abc"}),
        json!({"value": "abcdef", "confirm": true}),
    ] {
        let resp = post_json(state.clone(), PREVIEW, request.clone()).await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY, "{request}");
    }
}
