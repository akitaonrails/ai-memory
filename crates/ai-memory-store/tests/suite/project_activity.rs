//! Project recency combines capture, session starts, and visible page updates.

use ai_memory_core::{
    AgentKind, NewPage, NewSession, NewUser, PagePath, ProjectId, SessionId, Tier, UserRole,
    WorkspaceId,
};
use ai_memory_store::{AccessMode, GrantLevel, Store};
use rusqlite::{Connection, params};

const BASE: i64 = 1_700_000_000_000_000;

fn timestamp(at: i64) -> String {
    jiff::Timestamp::from_microsecond(at).unwrap().to_string()
}

async fn seed(
    store: &Store,
    ws: WorkspaceId,
    name: &str,
    sessions: &[i64],
    observation: Option<i64>,
    page: Option<i64>,
) -> ProjectId {
    let project = store
        .writer
        .get_or_create_project(ws, name, None)
        .await
        .unwrap();
    let mut session_id = None;
    for &at in sessions {
        let id = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: Some(at),
                id,
                workspace_id: ws,
                project_id: project,
                agent_kind: AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        session_id.get_or_insert(id);
    }
    if let Some(at) = observation {
        Connection::open(store.db_path()).unwrap().execute(
            "INSERT INTO observations (id, session_id, workspace_id, project_id, kind, title, body, created_at) \
             VALUES (?1, ?2, ?3, ?4, 'note', 'fixture', 'fixture', ?5)",
            params![ai_memory_core::ObservationId::new().as_bytes(), session_id.unwrap().as_bytes(), ws.as_bytes(), project.as_bytes(), at],
        ).unwrap();
    }
    if let Some(at) = page {
        add_page(store, ws, project, "notes/live.md", at, None).await;
    }
    project
}

async fn add_page(
    store: &Store,
    ws: WorkspaceId,
    project: ProjectId,
    path: &str,
    at: i64,
    expires_at: Option<i64>,
) {
    let id = store
        .writer
        .upsert_page(NewPage {
            workspace_id: ws,
            project_id: project,
            path: PagePath::new(path).unwrap(),
            title: "Fixture".into(),
            body: format!("Fixture {at}"),
            tier: Tier::Semantic,
            frontmatter_json: serde_json::json!({}),
            pinned: false,
            links: Vec::new(),
            author_id: None,
            expires_at: expires_at.map(|at| jiff::Timestamp::from_microsecond(at).unwrap()),
            entities: Vec::new(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();
    Connection::open(store.db_path())
        .unwrap()
        .execute(
            "UPDATE pages SET updated_at = ?1 WHERE id = ?2",
            params![at, id.as_bytes()],
        )
        .unwrap();
}

#[tokio::test]
async fn last_activity_chooses_the_latest_source_and_orders_both_project_lists() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store.writer.get_or_create_workspace("team").await.unwrap();
    seed(
        &store,
        ws,
        "page-newest",
        &[BASE],
        Some(BASE + 10),
        Some(BASE + 60),
    )
    .await;
    seed(
        &store,
        ws,
        "session-newest",
        &[BASE, BASE + 50],
        Some(BASE + 10),
        Some(BASE + 20),
    )
    .await;
    seed(
        &store,
        ws,
        "observation-newest",
        &[BASE],
        Some(BASE + 40),
        Some(BASE + 20),
    )
    .await;
    seed(&store, ws, "page-only", &[], None, Some(BASE + 30)).await;
    seed(&store, ws, "session-only", &[BASE + 20], None, None).await;
    seed(&store, ws, "before-epoch", &[-30], Some(-20), Some(-10)).await;
    seed(&store, ws, "empty", &[], None, None).await;

    let expected = vec![
        ("page-newest".to_owned(), Some(timestamp(BASE + 60))),
        ("session-newest".to_owned(), Some(timestamp(BASE + 50))),
        ("observation-newest".to_owned(), Some(timestamp(BASE + 40))),
        ("page-only".to_owned(), Some(timestamp(BASE + 30))),
        ("session-only".to_owned(), Some(timestamp(BASE + 20))),
        ("before-epoch".to_owned(), Some(timestamp(-10))),
        ("empty".to_owned(), None),
    ];
    for rows in [
        store.reader.list_projects_with_stats(None).await.unwrap(),
        store
            .reader
            .list_projects_with_stats_for_workspace("team".into(), None)
            .await
            .unwrap(),
    ] {
        let actual: Vec<_> = rows
            .into_iter()
            .map(|row| (row.project_name, row.last_activity))
            .collect();
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn expired_and_superseded_pages_do_not_advance_project_activity() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store.writer.get_or_create_workspace("team").await.unwrap();
    let project = seed(
        &store,
        ws,
        "active",
        &[BASE],
        Some(BASE + 30),
        Some(BASE + 20),
    )
    .await;
    add_page(&store, ws, project, "notes/expired.md", BASE + 100, Some(0)).await;
    add_page(&store, ws, project, "notes/history.md", BASE + 90, None).await;
    add_page(&store, ws, project, "notes/history.md", BASE + 10, None).await;
    let empty = seed(&store, ws, "expired-only", &[], None, None).await;
    add_page(&store, ws, empty, "notes/expired.md", BASE + 200, Some(0)).await;
    let rows = store.reader.list_projects_with_stats(None).await.unwrap();
    assert_eq!(rows[0].last_activity, Some(timestamp(BASE + 30)));
    assert_eq!(rows[0].page_count, 2);
    assert_eq!(rows[1].last_activity, None);
    assert_eq!(rows[1].page_count, 0);
}

#[tokio::test]
async fn named_project_stats_match_the_list_for_the_exact_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store.writer.get_or_create_workspace("team").await.unwrap();
    let other = store.writer.get_or_create_workspace("other").await.unwrap();
    let project = seed(
        &store,
        ws,
        "app",
        &[BASE, BASE + 20],
        Some(BASE + 30),
        Some(BASE + 10),
    )
    .await;
    add_page(&store, ws, project, "notes/expired.md", BASE + 100, Some(0)).await;
    seed(&store, other, "app", &[BASE + 100], None, Some(BASE + 200)).await;

    let named = store
        .reader
        .project_stats_by_name("team", "app", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(named.project_id, project.to_string());
    assert_eq!(named.page_count, 1);
    assert_eq!(named.session_count, 2);
    assert_eq!(named.observation_count, 1);
    assert_eq!(named.open_session_count, 2);
    assert_eq!(named.last_activity, Some(timestamp(BASE + 30)));
    let listed = store
        .reader
        .list_projects_with_stats(None)
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.project_id == named.project_id)
        .unwrap();
    assert_eq!(
        serde_json::to_value(named).unwrap(),
        serde_json::to_value(listed).unwrap(),
    );
    assert!(
        store
            .reader
            .project_stats_by_name("missing", "app", None)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn recent_restricted_activity_stays_hidden_until_the_viewer_has_a_grant() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store.writer.get_or_create_workspace("team").await.unwrap();
    seed(&store, ws, "open", &[], None, Some(BASE)).await;
    let private = seed(&store, ws, "private", &[], None, Some(BASE + 100)).await;
    store
        .writer
        .set_access_mode(private, AccessMode::Restricted)
        .await
        .unwrap();
    let viewer = store
        .writer
        .create_human_user(
            NewUser {
                username: "viewer".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    for scoped in [false, true] {
        let rows = if scoped {
            store
                .reader
                .list_projects_with_stats_for_workspace("team".into(), Some(viewer))
                .await
                .unwrap()
        } else {
            store
                .reader
                .list_projects_with_stats(Some(viewer))
                .await
                .unwrap()
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].project_name, "open");
        assert_eq!(rows[0].last_activity, Some(timestamp(BASE)));
    }
    assert!(
        store
            .reader
            .project_stats_by_name("team", "private", Some(viewer))
            .await
            .unwrap()
            .is_none()
    );
    store
        .writer
        .grant_memory(viewer, private, GrantLevel::Read, None)
        .await
        .unwrap();
    let rows = store
        .reader
        .list_projects_with_stats(Some(viewer))
        .await
        .unwrap();
    assert_eq!(rows[0].project_name, "private");
    assert_eq!(rows[0].last_activity, Some(timestamp(BASE + 100)));
    assert_eq!(rows.len(), 2);
    let named = store
        .reader
        .project_stats_by_name("team", "private", Some(viewer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(named.project_id, private.to_string());
    assert_eq!(named.last_activity, Some(timestamp(BASE + 100)));
}

#[tokio::test]
async fn list_readable_project_names_matches_list_projects_with_stats_across_all_caller_rungs() {
    use ai_memory_core::profile::EffectiveProfileShare;
    use ai_memory_store::{ScopeCaller, create_global_scope, create_profile_scope};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let default_ws = store
        .writer
        .get_or_create_workspace(ai_memory_core::DEFAULT_WORKSPACE_NAME)
        .await
        .unwrap();
    let team_ws = store.writer.get_or_create_workspace("team").await.unwrap();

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
    let viewer = store
        .writer
        .create_human_user(
            NewUser {
                username: "viewer".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    let outsider = store
        .writer
        .create_human_user(
            NewUser {
                username: "outsider".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();

    // Shared `default/_global` + two private per-operator `_profile.<user_id>` scopes.
    create_global_scope(&store.writer).await.unwrap();
    let alice_profile = create_profile_scope(
        &store.reader,
        &store.writer,
        EffectiveProfileShare::User,
        default_ws,
        Some(alice),
    )
    .await
    .unwrap();
    let viewer_profile = create_profile_scope(
        &store.reader,
        &store.writer,
        EffectiveProfileShare::User,
        default_ws,
        Some(viewer),
    )
    .await
    .unwrap();
    assert_eq!(alice_profile.workspace_id, default_ws);
    assert_eq!(viewer_profile.workspace_id, default_ws);
    let alice_profile_name = ai_memory_core::profile::user_profile_project(alice);
    let viewer_profile_name = ai_memory_core::profile::user_profile_project(viewer);

    // Restricted project in `default`, plus a workspace grant on `default` for `viewer`:
    // `viewer` must see `default/ws-granted-restricted` via the workspace grant, while
    // `alice`'s private `default/_profile.<alice>` MUST remain hidden!
    let (ws_granted_restricted, _) = store
        .writer
        .get_or_create_project_as(default_ws, "ws-granted-restricted", None, Some(alice))
        .await
        .unwrap();
    store
        .writer
        .set_access_mode(ws_granted_restricted, AccessMode::Restricted)
        .await
        .unwrap();
    store
        .writer
        .grant_workspace(viewer, default_ws, GrantLevel::Read, None)
        .await
        .unwrap();

    // Open active project, open zero-activity project, creator-restricted zero-activity
    // project, explicitly granted restricted project, and ungranted restricted project.
    seed(&store, team_ws, "open-active", &[], None, Some(BASE)).await;
    store
        .writer
        .get_or_create_project(team_ws, "open-empty", None)
        .await
        .unwrap();
    let (creator_restricted, _) = store
        .writer
        .get_or_create_project_as(team_ws, "creator-restricted", None, Some(viewer))
        .await
        .unwrap();
    store
        .writer
        .set_access_mode(creator_restricted, AccessMode::Restricted)
        .await
        .unwrap();
    let (granted_restricted, _) = store
        .writer
        .get_or_create_project_as(team_ws, "granted-restricted", None, Some(alice))
        .await
        .unwrap();
    store
        .writer
        .set_access_mode(granted_restricted, AccessMode::Restricted)
        .await
        .unwrap();
    store
        .writer
        .grant_memory(viewer, granted_restricted, GrantLevel::Read, None)
        .await
        .unwrap();
    let (ungranted_restricted, _) = store
        .writer
        .get_or_create_project_as(team_ws, "ungranted-restricted", None, Some(alice))
        .await
        .unwrap();
    store
        .writer
        .set_access_mode(ungranted_restricted, AccessMode::Restricted)
        .await
        .unwrap();

    let sort_pairs = |mut v: Vec<(String, String)>| {
        v.sort();
        v
    };
    let stats_pairs = |rows: Vec<ai_memory_store::ProjectSummary>| {
        sort_pairs(
            rows.into_iter()
                .map(|r| (r.workspace_name, r.project_name))
                .collect(),
        )
    };

    // 1. Unrestricted (including `None` ergonomics via `impl Into<ScopeCaller>`):
    let unrestricted_from_none = sort_pairs(
        store
            .reader
            .list_readable_project_names(None)
            .await
            .unwrap(),
    );
    let unrestricted = sort_pairs(
        store
            .reader
            .list_readable_project_names(ScopeCaller::Unrestricted)
            .await
            .unwrap(),
    );
    let unrestricted_stats = stats_pairs(
        store
            .reader
            .list_projects_with_stats(ScopeCaller::Unrestricted)
            .await
            .unwrap(),
    );
    assert_eq!(unrestricted_from_none, unrestricted);
    assert_eq!(unrestricted, unrestricted_stats);
    assert_eq!(
        unrestricted,
        sort_pairs(vec![
            ("default".into(), "_global".into()),
            ("default".into(), alice_profile_name.clone()),
            ("default".into(), viewer_profile_name.clone()),
            ("default".into(), "ws-granted-restricted".into()),
            ("team".into(), "creator-restricted".into()),
            ("team".into(), "granted-restricted".into()),
            ("team".into(), "open-active".into()),
            ("team".into(), "open-empty".into()),
            ("team".into(), "ungranted-restricted".into()),
        ]),
    );

    // 2. ProxyUser: private `_profile.<user_id>` projects MUST be hidden (#2564 / GHSA-v4vw-rf7v-cxgf).
    let proxy_names = sort_pairs(
        store
            .reader
            .list_readable_project_names(ScopeCaller::ProxyUser)
            .await
            .unwrap(),
    );
    let proxy_stats = stats_pairs(
        store
            .reader
            .list_projects_with_stats(ScopeCaller::ProxyUser)
            .await
            .unwrap(),
    );
    assert_eq!(proxy_names, proxy_stats);
    assert_eq!(
        proxy_names,
        sort_pairs(vec![
            ("default".into(), "_global".into()),
            ("default".into(), "ws-granted-restricted".into()),
            ("team".into(), "creator-restricted".into()),
            ("team".into(), "granted-restricted".into()),
            ("team".into(), "open-active".into()),
            ("team".into(), "open-empty".into()),
            ("team".into(), "ungranted-restricted".into()),
        ]),
    );
    assert!(!proxy_names.contains(&("default".into(), alice_profile_name.clone())));
    assert!(!proxy_names.contains(&("default".into(), viewer_profile_name.clone())));

    // 3. User(viewer): hides ungranted restricted and workspace-granted foreign `_profile.<alice>`,
    // while keeping open, zero-activity, creator, project-granted, workspace-granted, own profile, and `_global`.
    let viewer_from_some = sort_pairs(
        store
            .reader
            .list_readable_project_names(Some(viewer))
            .await
            .unwrap(),
    );
    let viewer_names = sort_pairs(
        store
            .reader
            .list_readable_project_names(ScopeCaller::User(viewer))
            .await
            .unwrap(),
    );
    let viewer_stats = stats_pairs(
        store
            .reader
            .list_projects_with_stats(ScopeCaller::User(viewer))
            .await
            .unwrap(),
    );
    assert_eq!(viewer_from_some, viewer_names);
    assert_eq!(viewer_names, viewer_stats);
    assert_eq!(
        viewer_names,
        sort_pairs(vec![
            ("default".into(), "_global".into()),
            ("default".into(), viewer_profile_name.clone()),
            ("default".into(), "ws-granted-restricted".into()),
            ("team".into(), "creator-restricted".into()),
            ("team".into(), "granted-restricted".into()),
            ("team".into(), "open-active".into()),
            ("team".into(), "open-empty".into()),
        ]),
    );
    assert!(!viewer_names.contains(&("team".into(), "ungranted-restricted".into())));
    assert!(!viewer_names.contains(&("default".into(), alice_profile_name)));

    // 4. User(outsider) control: zero grants, sees only open projects (including zero-activity) and `default/_global`.
    let outsider_names = sort_pairs(
        store
            .reader
            .list_readable_project_names(ScopeCaller::User(outsider))
            .await
            .unwrap(),
    );
    let outsider_stats = stats_pairs(
        store
            .reader
            .list_projects_with_stats(ScopeCaller::User(outsider))
            .await
            .unwrap(),
    );
    assert_eq!(outsider_names, outsider_stats);
    assert_eq!(
        outsider_names,
        sort_pairs(vec![
            ("default".into(), "_global".into()),
            ("team".into(), "open-active".into()),
            ("team".into(), "open-empty".into()),
        ]),
    );
}
