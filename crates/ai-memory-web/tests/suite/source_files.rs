//! Adversarial security-boundary tests for `GET /api/v1/source-files`.

use ai_memory_core::{
    ActorContext, AuthLevel, AuthorizedViewer, NewUser, PagePath, Tier, UserId, UserRole,
};
use ai_memory_store::{AccessMode, GrantLevel, PageWithSourceFiles, Store};
use ai_memory_web::{Recall, WebMountSpec, split_web_routers};
use ai_memory_wiki::{Wiki, WritePageRequest};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use tower::ServiceExt;

fn mounted_api(store: &Store, wiki: Wiki) -> (axum::Router, axum::Router) {
    let split = split_web_routers(
        true,
        store.reader.clone(),
        wiki,
        WebMountSpec {
            enable_api: true,
            web_ui_dir: None,
            cors_origins: &[],
            web_slug: "/web",
            base_href: "/web/",
            base_path: "",
            trusted_proxy_identity: false,
            recall: Recall::default(),
            runtime: None,
            health: None,
        },
    )
    .unwrap();
    (split.public, split.protected)
}

/// Mirrors `serve.rs`'s `require_dual_auth` wrapper around `split.protected`:
/// when auth is enabled, an unauthenticated (`AuthLevel::Anonymous`) request
/// is rejected with `401 Unauthorized` before reaching `protected`, while
/// `Root` and `User` check `Capability::NormalRead`.
async fn get_with_auth_gate(
    app: &axum::Router,
    uri: &str,
    auth_enabled: bool,
    level: AuthLevel,
    viewer: Option<UserId>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    if auth_enabled && level == AuthLevel::Anonymous {
        return (
            StatusCode::UNAUTHORIZED,
            axum::http::HeaderMap::new(),
            String::new(),
        );
    }
    level
        .authorize(ai_memory_core::Capability::NormalRead, true)
        .expect("NormalRead allowed for authenticated callers");
    let mut req = Request::builder().uri(uri).extension(level);
    if let Some(uid) = viewer {
        req = req.extension(AuthorizedViewer(uid));
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn source_files_api_enforces_auth_no_create_scope_and_restricted_project_grants() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();

    store
        .writer
        .set_new_project_mode(AccessMode::Restricted)
        .await
        .unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("acme".to_owned())
        .await
        .unwrap();
    let restricted_proj = store
        .writer
        .get_or_create_project(ws, "vault".to_owned(), None)
        .await
        .unwrap();
    let sibling_proj = store
        .writer
        .get_or_create_project(ws, "other".to_owned(), None)
        .await
        .unwrap();

    let alice = store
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
    let bob = store
        .writer
        .create_human_user(
            NewUser {
                username: "bob".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    store
        .writer
        .grant_memory(alice, restricted_proj, GrantLevel::Read, None)
        .await
        .unwrap();
    store
        .writer
        .grant_memory(bob, sibling_proj, GrantLevel::Read, None)
        .await
        .unwrap();

    wiki.write_page(WritePageRequest {
        workspace_id: ws,
        project_id: restricted_proj,
        path: PagePath::new("_rules/auth.md").unwrap(),
        frontmatter: serde_json::json!({
            "kind": "rule",
            "source_files": [{ "path": "src/auth.rs", "commit": "ABCDEF1" }]
        }),
        body: "# Auth rule\n\nCheck capabilities.".into(),
        tier: Tier::Procedural,
        pinned: true,
        title: Some("Auth rule".into()),
        admission_ctx: None,
        author_id: None,
        actor: ActorContext::anonymous(),
        evidence: Vec::new(),
        trust_class: None,
    })
    .await
    .unwrap();

    wiki.write_page(WritePageRequest {
        workspace_id: ws,
        project_id: sibling_proj,
        path: PagePath::new("decisions/other.md").unwrap(),
        frontmatter: serde_json::json!({
            "kind": "decision",
            "source_files": [{ "path": "src/other.rs", "commit": "1234567" }]
        }),
        body: "# Other project\n\nSibling.".into(),
        tier: Tier::Semantic,
        pinned: false,
        title: Some("Other project".into()),
        admission_ctx: None,
        author_id: None,
        actor: ActorContext::anonymous(),
        evidence: Vec::new(),
        trust_class: None,
    })
    .await
    .unwrap();

    let (public, app) = mounted_api(&store, wiki);

    // 1. `/api/v1/source-files` is never mounted on the unauthenticated `public` router,
    //    and anonymous requests to `protected` are refused 401 when auth is enabled.
    let public_probe = public
        .oneshot(
            Request::builder()
                .uri("/api/v1/source-files?workspace=acme&project=vault")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(public_probe.status(), StatusCode::NOT_FOUND);

    let (status, _, _) = get_with_auth_gate(
        &app,
        "/api/v1/source-files?workspace=acme&project=vault",
        true,
        AuthLevel::Anonymous,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 2. Partial or missing scope refused with 400.
    for bad_uri in [
        "/api/v1/source-files",
        "/api/v1/source-files?workspace=acme",
        "/api/v1/source-files?project=vault",
        "/api/v1/source-files?workspace=&project=vault",
        "/api/v1/source-files?workspace=acme&project=%20",
    ] {
        let (status, _, body) =
            get_with_auth_gate(&app, bad_uri, true, AuthLevel::Root, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_uri}: {body}");
    }

    // 3. Unknown workspace/project refused with 404 and creates nothing (no-create!).
    let projects_before = store
        .reader
        .list_projects_with_stats(None)
        .await
        .unwrap()
        .len();
    for missing_uri in [
        "/api/v1/source-files?workspace=acme&project=does-not-exist",
        "/api/v1/source-files?workspace=ghost-ws&project=vault",
    ] {
        let (status, _, body) =
            get_with_auth_gate(&app, missing_uri, true, AuthLevel::Root, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing_uri}: {body}");
    }
    let projects_after = store
        .reader
        .list_projects_with_stats(None)
        .await
        .unwrap()
        .len();
    assert_eq!(
        projects_after, projects_before,
        "GET /api/v1/source-files must never create a workspace or project"
    );

    // 4. Restricted project refuses ungranted DB user `bob` with 403.
    let (status, _, body) = get_with_auth_gate(
        &app,
        "/api/v1/source-files?workspace=acme&project=vault",
        true,
        AuthLevel::User,
        Some(bob),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        !body.contains("src/auth.rs"),
        "must not leak source_files: {body}"
    );

    // 5. Legitimate controls: granted reader `alice` and `Root` both receive 200 + private, no-store,
    //    and sibling project's `decisions/other.md` never leaks into `acme/vault`.
    for (label, level, viewer) in [
        ("granted-reader", AuthLevel::User, Some(alice)),
        ("root", AuthLevel::Root, None),
    ] {
        let (status, headers, body) = get_with_auth_gate(
            &app,
            "/api/v1/source-files?workspace=acme&project=vault",
            true,
            level,
            viewer,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label}: {body}");
        assert_eq!(
            headers
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("private, no-store"),
            "{label}"
        );
        let parsed: Vec<PageWithSourceFiles> = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.len(), 1, "{label}: {parsed:?}");
        assert_eq!(parsed[0].path, "_rules/auth.md");
        assert_eq!(parsed[0].title, "Auth rule");
        assert_eq!(parsed[0].tier, Tier::Procedural);
        assert_eq!(parsed[0].kind.as_deref(), Some("rule"));
        assert_eq!(parsed[0].source_files[0].path, "src/auth.rs");
        assert_eq!(parsed[0].source_files[0].commit, "abcdef1");
    }
}
