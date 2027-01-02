//! `GET /scope` reports the project a capture with the same parameters is
//! stored in, and creates, claims and reveals nothing else (#3144).
//!
//! The server routes a capture by state a client cannot see: the project that
//! already holds a repository identity, or the stored repository root a
//! subdirectory sits in. Each case below captures through `POST /hook`, then
//! checks that `/scope` names the project the capture actually landed in.

use std::sync::Arc;

use ai_memory_core::{
    AuthorizedViewer, IngestMetrics, NewUser, ProjectId, Sanitizer, SessionId, UserRole,
    WorkspaceId,
};
use ai_memory_store::{ReaderPool, Store};
use ai_memory_wiki::Wiki;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tempfile::TempDir;
use tower::ServiceExt;

use crate::router::{
    CwdProbes, DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT, HookState, IngestGates, IngestRateLimiter,
    ProjectCacheStore, SessionAgents, SubagentSessionSet, hook_router,
};

struct Fixture {
    _tmp: TempDir,
    root: std::path::PathBuf,
    store: Store,
    app: axum::Router,
}

async fn fixture() -> Fixture {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let root = tmp.path().join("checkouts");
    std::fs::create_dir_all(&root).unwrap();
    let store = Store::open(&data).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "default", None)
        .await
        .unwrap();
    let wiki = Wiki::new(&data, store.writer.clone()).unwrap();
    let state = HookState {
        ingest_metrics: Arc::new(IngestMetrics::default()),
        workspace_id: ws,
        project_id: proj,
        writer: store.writer.clone(),
        reader: store.reader.clone(),
        wiki,
        consolidator: None,
        sanitizer: Sanitizer::default(),
        project_cache: Arc::new(tokio::sync::Mutex::new(ProjectCacheStore::default())),
        active_project: ai_memory_core::ActiveProject::new(),
        consolidate_on_session_end: false,
        session_consolidation_notify: None,
        profile_notify: None,
        capture_assistant_enabled: false,
        assistant_excerpt_max_bytes: crate::ASSISTANT_EXCERPT_MAX_BYTES,
        claim_handoff_on_session_start: false,
        deliver_handoff_on_session_start: true,
        deliver_recovery_on_session_start: true,
        create_handoff_on_session_end: false,
        subagent_sessions: Arc::new(tokio::sync::Mutex::new(SubagentSessionSet::default())),
        ingest_rate: Arc::new(tokio::sync::Mutex::new(IngestRateLimiter::disabled())),
        home_dir: None,
        trusted_proxy_identity: false,
        ingest_semaphore: Arc::new(tokio::sync::Semaphore::new(
            DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT,
        )),
        ingest_gates: IngestGates::default(),
        session_agents: SessionAgents::default(),
        project_briefs: crate::ProjectBriefs::default(),
        cwd_probes: CwdProbes::default(),
        per_user_slots: false,
        mid_session_routing: ai_memory_core::MidSessionRouting::default(),
        profile: ai_memory_core::profile::ProfileSettings::default(),
        ingest_drop_list: crate::drop_list::IngestDropList::default(),
        record_tool_names: false,
        skip_wiki_checkpoints: true,
        index_file_paths: false,
    };
    Fixture {
        _tmp: tmp,
        root,
        store,
        app: hook_router(state),
    }
}

impl Fixture {
    fn checkout(&self, name: &str) -> String {
        let dir = self.root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir.to_string_lossy().into_owned()
    }

    fn git_checkout(&self, name: &str) -> String {
        let dir = self.checkout(name);
        git2::Repository::init(&dir).unwrap();
        dir
    }

    /// Capture one session start with `params` and wait until it is stored;
    /// returns the `(workspace, project)` it landed in.
    async fn capture(&self, params: &[(&str, &str)]) -> (WorkspaceId, ProjectId) {
        let native = format!("hermes-{}", uuid::Uuid::new_v4());
        let query = encode(
            &[
                ("event", "session-start"),
                ("agent", "hermes"),
                ("session_id", native.as_str()),
            ],
            params,
        );
        let response = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/hook?{query}"))
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response.status().is_success(), "{}", response.status());
        let session = SessionId::from_native(&native);
        for _ in 0..500 {
            if let Some((ws, proj, _)) =
                self.store.reader.find_session_scope(session).await.unwrap()
            {
                return (ws, proj);
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("session {native} was never stored");
    }

    async fn scope(
        &self,
        params: &[(&str, &str)],
        viewer: Option<ai_memory_core::UserId>,
    ) -> (StatusCode, String) {
        let query = encode(&[("agent", "hermes")], params);
        let mut request = Request::builder()
            .method("GET")
            .uri(format!("/scope?{query}"))
            .body(Body::empty())
            .unwrap();
        if let Some(viewer) = viewer {
            request.extensions_mut().insert(AuthorizedViewer(viewer));
        }
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    async fn scope_ok(&self, params: &[(&str, &str)]) -> serde_json::Value {
        let (status, body) = self.scope(params, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    async fn name_of(&self, (ws, proj): (WorkspaceId, ProjectId)) -> String {
        self.store
            .reader
            .scope_row_by_ids(ws, proj)
            .await
            .unwrap()
            .unwrap()
            .project_name
    }

    async fn project_count(&self) -> usize {
        count_projects(&self.store.reader).await
    }
}

async fn count_projects(reader: &ReaderPool) -> usize {
    reader
        .list_projects_with_stats(None::<ai_memory_core::UserId>)
        .await
        .unwrap()
        .len()
}

fn encode(base: &[(&str, &str)], params: &[(&str, &str)]) -> String {
    let pairs: Vec<&(&str, &str)> = base.iter().chain(params).collect();
    serde_urlencoded::to_string(pairs).unwrap()
}

fn assert_scope(answer: &serde_json::Value, name: &str, landed: (WorkspaceId, ProjectId)) {
    assert_eq!(answer["workspace"], "default", "{answer}");
    assert_eq!(answer["project"], name, "{answer}");
    assert_eq!(answer["workspace_id"], landed.0.to_string(), "{answer}");
    assert_eq!(answer["project_id"], landed.1.to_string(), "{answer}");
}

/// The issue's first case: two checkouts declaring one explicit identity are
/// stored in the project the first one created, which `/scope` names for the
/// second checkout although its folder is called something else.
#[tokio::test]
async fn a_second_checkout_with_the_same_explicit_identity_is_told_the_first_ones_project() {
    let f = fixture().await;
    let alpha = f.checkout("alpha");
    let beta = f.checkout("beta");
    let identity = [("identity", "acme/app"), ("identity_src", "explicit")];
    let first = f
        .capture(&[&[("cwd", alpha.as_str())][..], &identity].concat())
        .await;
    assert_eq!(f.name_of(first).await, "alpha");

    let beta_params = [&[("cwd", beta.as_str())][..], &identity].concat();
    let answer = f.scope_ok(&beta_params).await;
    let second = f.capture(&beta_params).await;
    assert_eq!(second, first, "the capture follows the identity");
    assert_scope(&answer, "alpha", second);
}

/// The issue's second case, `identity_style = "host_path"`: the project keeps
/// the first checkout's folder name.
#[tokio::test]
async fn a_host_path_identity_names_the_project_the_first_checkout_created() {
    let f = fixture().await;
    let api = f.checkout("api");
    let fix_login = f.checkout("fix-login");
    let identity = [
        ("identity", "github.com/acme/api"),
        ("identity_src", "git_remote"),
        ("identity_style", "host_path"),
    ];
    let first = f
        .capture(&[&[("cwd", api.as_str())][..], &identity].concat())
        .await;
    assert_eq!(f.name_of(first).await, "api");

    let params = [&[("cwd", fix_login.as_str())][..], &identity].concat();
    let answer = f.scope_ok(&params).await;
    let second = f.capture(&params).await;
    assert_eq!(second, first);
    assert_scope(&answer, "api", second);
}

/// Control: the default path style names the project after the repository,
/// which every checkout already predicts.
#[tokio::test]
async fn a_path_style_identity_names_the_repository_project() {
    let f = fixture().await;
    let identity = [
        ("identity", "github.com/acme/other"),
        ("identity_src", "git_remote"),
        ("identity_style", "path"),
    ];
    let first = f
        .capture(&[&[("cwd", f.checkout("other").as_str())][..], &identity].concat())
        .await;
    let worktree = f.checkout("other-worktree");
    let params = [&[("cwd", worktree.as_str())][..], &identity].concat();
    let answer = f.scope_ok(&params).await;
    let second = f.capture(&params).await;
    assert_eq!(second, first);
    assert_scope(&answer, "acme-other", second);
}

/// A session in a repository subdirectory, with no remote and no marker, is
/// stored in the project opened at the repository root.
#[tokio::test]
async fn a_repository_subdirectory_is_told_the_root_project() {
    let f = fixture().await;
    let root = f.git_checkout("proj");
    let sub = format!("{root}/sub");
    std::fs::create_dir_all(&sub).unwrap();
    let first = f.capture(&[("cwd", root.as_str())]).await;
    assert_eq!(f.name_of(first).await, "proj");

    let answer = f.scope_ok(&[("cwd", sub.as_str())]).await;
    let second = f.capture(&[("cwd", sub.as_str())]).await;
    assert_eq!(second, first);
    assert_scope(&answer, "proj", second);
}

/// A capture that claims a 2.x project and promotes it to the repository's
/// path-style name is reported under the name it will carry, with the same id.
#[tokio::test]
async fn a_project_the_capture_will_promote_is_reported_under_its_new_name() {
    let f = fixture().await;
    let other = f.checkout("other");
    let legacy = f.capture(&[("cwd", other.as_str())]).await;
    assert_eq!(f.name_of(legacy).await, "other");
    let params = [
        ("cwd", other.as_str()),
        ("identity", "github.com/acme/other"),
        ("identity_src", "git_remote"),
        ("identity_style", "path"),
    ];

    let answer = f.scope_ok(&params).await;
    assert_eq!(
        f.name_of(legacy).await,
        "other",
        "the lookup renamed nothing"
    );
    let promoted = f.capture(&params).await;
    assert_eq!(promoted, legacy);
    assert_eq!(f.name_of(promoted).await, "acme-other");
    assert_scope(&answer, "acme-other", promoted);
}

/// A scope no capture has opened is a 404, and the lookup creates no
/// workspace, project or identity claim on the way.
#[tokio::test]
async fn an_unopened_scope_is_not_found_and_nothing_is_created() {
    let f = fixture().await;
    let fresh = f.checkout("fresh");
    let legacy_dir = f.checkout("legacy");
    f.capture(&[("cwd", legacy_dir.as_str())]).await;
    let before = f.project_count().await;

    for params in [
        vec![("cwd", fresh.as_str())],
        vec![
            ("cwd", fresh.as_str()),
            ("identity", "github.com/acme/fresh"),
            ("identity_src", "git_remote"),
        ],
        vec![("cwd", fresh.as_str()), ("workspace", "ghost")],
        vec![
            ("cwd", fresh.as_str()),
            ("project", "declared"),
            ("project_src", "marker"),
        ],
    ] {
        let (status, body) = f.scope(&params, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{params:?}: {body}");
    }
    // The 2.x project is the capture's claim candidate; looking it up with an
    // identity must not claim it.
    let answer = f
        .scope_ok(&[
            ("cwd", legacy_dir.as_str()),
            ("identity", "github.com/acme/legacy"),
            ("identity_src", "git_remote"),
            ("identity_style", "host_path"),
        ])
        .await;
    assert_eq!(answer["project"], "legacy");

    assert_eq!(f.project_count().await, before);
    assert!(
        f.store
            .reader
            .find_workspace("ghost".into())
            .await
            .unwrap()
            .is_none()
    );
    let ws = f
        .store
        .reader
        .find_workspace("default".into())
        .await
        .unwrap()
        .unwrap();
    let legacy = f
        .store
        .reader
        .find_project(ws, "legacy".into())
        .await
        .unwrap()
        .unwrap();
    let row = f
        .store
        .reader
        .scope_row_by_ids(ws, legacy)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.identity, None, "the lookup claimed the identity");
}

/// An identity held by a project in another workspace is never reported for
/// this one: the lookup stays inside the requested workspace. Control: asking
/// in that workspace names its project.
#[tokio::test]
async fn an_identity_owned_in_another_workspace_is_not_reported() {
    let f = fixture().await;
    let elsewhere = f.checkout("elsewhere");
    let here = f.checkout("here");
    let identity = [("identity", "acme/shared"), ("identity_src", "explicit")];
    let owned = f
        .capture(
            &[
                &[("cwd", elsewhere.as_str()), ("workspace", "other")][..],
                &identity,
            ]
            .concat(),
        )
        .await;

    let (status, body) = f
        .scope(&[&[("cwd", here.as_str())][..], &identity].concat(), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("elsewhere"), "{body}");

    let answer = f
        .scope_ok(
            &[
                &[("cwd", here.as_str()), ("workspace", "other")][..],
                &identity,
            ]
            .concat(),
        )
        .await;
    assert_eq!(answer["workspace"], "other");
    assert_eq!(answer["project"], "elsewhere");
    assert_eq!(answer["project_id"], owned.1.to_string());
}

/// A user without Read on the project a capture routes to learns neither its
/// name nor its id; a user granted Read gets the answer.
#[tokio::test]
async fn a_restricted_project_is_refused_without_naming_it() {
    let f = fixture().await;
    let alpha = f.checkout("secret-alpha");
    let beta = f.checkout("beta");
    let identity = [("identity", "acme/secret"), ("identity_src", "explicit")];
    let owned = f
        .capture(&[&[("cwd", alpha.as_str())][..], &identity].concat())
        .await;
    f.store
        .writer
        .set_access_mode(owned.1, ai_memory_store::AccessMode::Restricted)
        .await
        .unwrap();
    let human = |name: &'static str| {
        let writer = f.store.writer.clone();
        async move {
            writer
                .create_human_user(
                    NewUser {
                        username: name.into(),
                        name: None,
                        email: None,
                    },
                    UserRole::User,
                    None,
                    false,
                )
                .await
                .unwrap()
        }
    };
    let alice = human("alice").await;
    let bob = human("bob").await;
    f.store
        .writer
        .grant_memory(alice, owned.1, ai_memory_store::GrantLevel::Read, None)
        .await
        .unwrap();
    let params = [&[("cwd", beta.as_str())][..], &identity].concat();

    let (status, body) = f.scope(&params, Some(bob)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!body.contains("secret-alpha"), "named the project: {body}");
    assert!(
        !body.contains(&owned.1.to_string()),
        "leaked the id: {body}"
    );

    let (status, body) = f.scope(&params, Some(alice)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("secret-alpha"), "{body}");
}

/// A managed run's scope is fixed by its wrapper; the lookup refuses it rather
/// than answer by name.
#[tokio::test]
async fn a_managed_run_query_is_refused() {
    let f = fixture().await;
    let dir = f.checkout("managed");
    let run = uuid::Uuid::now_v7().to_string();
    let (status, _) = f
        .scope(
            &[("cwd", dir.as_str()), ("managed_run", run.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// An empty `workspace` is no override: the capture stores the session in the
/// default workspace, and `/scope` names that project instead of a 404.
#[tokio::test]
async fn an_empty_workspace_reads_like_the_capture() {
    let f = fixture().await;
    let dir = f.checkout("empty-ws");
    let params = [("cwd", dir.as_str()), ("workspace", "")];
    let landed = f.capture(&params).await;

    let answer = f.scope_ok(&params).await;
    assert_scope(&answer, "empty-ws", landed);
}

/// A `project_src` without a `project` describes no override, so the capture
/// routes by the identity; `/scope` follows it to the same project.
#[tokio::test]
async fn a_project_src_without_a_project_reads_like_the_capture() {
    let f = fixture().await;
    let first = f.git_checkout("acme-first");
    let second = f.git_checkout("acme-second");
    let identity = [
        ("identity", "github.com/acme/shared"),
        ("identity_src", "git_remote"),
    ];
    let first_landed = f
        .capture(&[[("cwd", first.as_str())].as_slice(), &identity].concat())
        .await;
    let params = [
        [("cwd", second.as_str()), ("project_src", "marker")].as_slice(),
        &identity,
    ]
    .concat();
    let landed = f.capture(&params).await;
    assert_eq!(landed, first_landed);

    let answer = f.scope_ok(&params).await;
    assert_scope(&answer, "acme-first", landed);
}

/// Marker aliases the capture drops are a client error, not a server failure,
/// and the lookup creates nothing.
#[tokio::test]
async fn invalid_marker_aliases_are_a_bad_request() {
    let f = fixture().await;
    let dir = f.git_checkout("aliased");
    let before = f.project_count().await;
    for aliases in ["[\"../foreign\"]", "not json"] {
        let (status, body) = f
            .scope(
                &[
                    ("cwd", dir.as_str()),
                    ("project", "aliased"),
                    ("project_src", "marker"),
                    ("identity", "github.com/acme/aliased"),
                    ("identity_src", "git_remote"),
                    ("aliases", aliases),
                ],
                None,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{aliases}: {body}");
    }
    assert_eq!(f.project_count().await, before);
}
