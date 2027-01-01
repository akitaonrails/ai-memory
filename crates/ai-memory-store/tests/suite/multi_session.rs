//! Integration tests for the multi-session and multi-user scenarios.
//!
//! These are the guarantees a team and a parallel-harness workflow depend on,
//! and they are deliberately at integration level: the unit tests around them
//! exercise one session at a time, which is exactly the shape that cannot see
//! a collaboration or concurrency defect.
//!
//! Two halves, and they pull in opposite directions:
//!
//! * **Shared** — knowledge written by one operator must be readable by
//!   another in the same project. Pages carry an `author_id` for attribution,
//!   and it must never become a filter.
//! * **Owned** — a handoff is a baton. Exactly one session may take it, and a
//!   second attempt must not be able to steal it.
//!
//! Anything that makes pages owner-filtered, or handoffs stealable, breaks a
//! core capability rather than a detail.

use ai_memory_core::{
    ActorContext, AgentKind, FeedbackKind, HandoffAcceptance, HandoffState, IdentityKey,
    NewHandoff, NewPage, NewSession, NewUser, OwnerFilter, PagePath, ProjectId, SessionId, Tier,
    UserRole, WorkspaceId, owner_stamp,
};
use ai_memory_store::{
    ConditionalUpsert, DecayParams, LinkOrAdoptManagedRunSession, ManagedRunHookIdentity,
    ManagedRunSessionLink, ManagedSessionBoundary, PagePrecondition, PrepareWorkstreamRun, Store,
    StoreError, WorkstreamSelection,
};

fn operator(name: &str) -> String {
    IdentityKey::User(name.into()).storage_key()
}

async fn scope(store: &Store) -> (WorkspaceId, ProjectId) {
    let ws = store
        .writer
        .get_or_create_workspace("acme".to_string())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "shared-app".to_string(), None)
        .await
        .unwrap();
    (ws, proj)
}

/// Open a real session row. `accept_handoff` requires the receiver to exist —
/// a guard worth keeping, so the tests satisfy it rather than route around it.
async fn open_session(
    store: &Store,
    ws: WorkspaceId,
    proj: ProjectId,
    agent_kind: AgentKind,
) -> SessionId {
    let id = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id,
            workspace_id: ws,
            project_id: proj,
            agent_kind,
            cwd: Some("/repo".into()),
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    id
}

/// A SessionEnd digest takes a raw session id internally, but the reader must
/// still require the admitted scope. Otherwise a future caller could render a
/// foreign project's prompts merely by learning its id.
#[tokio::test]
async fn session_end_readers_refuse_foreign_session_ids() {
    use ai_memory_core::{NewObservation, ObservationKind, Sanitized, Sanitizer};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let home = store
        .writer
        .get_or_create_project(ws, "home", None)
        .await
        .unwrap();
    let sibling = store
        .writer
        .get_or_create_project(ws, "sibling", None)
        .await
        .unwrap();
    let other_ws = store.writer.get_or_create_workspace("other").await.unwrap();
    let session = open_session(&store, ws, home, AgentKind::Codex).await;
    store
        .writer
        .insert_observation(Sanitized::new(
            NewObservation {
                occurred_at: None,
                session_id: session,
                workspace_id: ws,
                project_id: home,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "private prompt".into(),
                body: "foreign scopes must not read this".into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
            &Sanitizer::builtin(),
        ))
        .await
        .unwrap();

    assert!(
        store
            .reader
            .session_has_substantive_observation(ws, home, session)
            .await
            .unwrap(),
        "the owning scope is the legitimate control"
    );
    let total = store
        .reader
        .read_session_observations(ws, home, session, |snapshot| {
            Ok(snapshot.kind_summary()?.total)
        })
        .await
        .unwrap();
    assert_eq!(total, 1);

    for (attempt_ws, attempt_project) in [(ws, sibling), (other_ws, home)] {
        assert!(
            !store
                .reader
                .session_has_substantive_observation(attempt_ws, attempt_project, session)
                .await
                .unwrap(),
            "a foreign scope must not learn the session's substantive state"
        );
        let error = store
            .reader
            .read_session_observations(attempt_ws, attempt_project, session, |snapshot| {
                Ok(snapshot.kind_summary()?.total)
            })
            .await
            .unwrap_err();
        assert!(matches!(error, StoreError::SessionCollision));
    }

    let missing = SessionId::new();
    let error = store
        .reader
        .read_session_observations(ws, home, missing, |snapshot| {
            Ok(snapshot.kind_summary()?.total)
        })
        .await
        .unwrap_err();
    assert!(
        matches!(error, StoreError::SessionCollision),
        "missing and foreign ids deliberately expose the same refusal"
    );
}

/// The point-fetch rowid API is scoped to the snapshot's session: a
/// `rowid` belonging to another session is refused through a legitimate
/// snapshot, while the session's own rowid is returned (the legitimate
/// control). A constructor-only test cannot see the removal of the
/// `session_id = ?1` predicate alone — this one hands a foreign rowid to a
/// legitimate session and asserts the refusal.
#[tokio::test]
async fn rowid_fetch_refuses_foreign_sessions_with_legitimate_control() {
    use ai_memory_core::{NewObservation, ObservationKind, Sanitized, Sanitizer};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let session_a = open_session(&store, ws, proj, AgentKind::Codex).await;
    let session_b = open_session(&store, ws, proj, AgentKind::Codex).await;
    let sanitizer = Sanitizer::builtin();
    for (session, tag) in [(session_a, "a"), (session_b, "b")] {
        for i in 0..12u32 {
            store
                .writer
                .insert_observation(Sanitized::new(
                    NewObservation {
                        occurred_at: None,
                        session_id: session,
                        workspace_id: ws,
                        project_id: proj,
                        kind: ObservationKind::PostToolUse,
                        extension: None,
                        source_event: None,
                        title: "routine".into(),
                        body: format!("{tag} row {i}"),
                        importance: 1,
                        file_path: None,
                        trust_class: None,
                    },
                    &sanitizer,
                ))
                .await
                .unwrap();
        }
    }

    // Each session's first rowid: session B's rows landed after session
    // A's, so the rowids are distinct.
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    let first_rowid = |session: SessionId| {
        conn.query_row(
            "SELECT rowid FROM observations WHERE session_id = ?1 ORDER BY rowid LIMIT 1",
            rusqlite::params![session.as_bytes()],
            |row| row.get(0),
        )
        .unwrap()
    };
    let rowid_a = first_rowid(session_a);
    let rowid_b = first_rowid(session_b);
    assert_ne!(rowid_a, rowid_b, "the attack needs distinct rowids");

    // Legitimate control: a session reads its own rowid through its own
    // legitimate snapshot.
    let own = store
        .reader
        .read_session_observations_in_scope(ws, proj, session_a, move |snapshot| {
            snapshot.row_by_rowid(rowid_a)
        })
        .await
        .unwrap();
    assert_eq!(
        own.as_ref().map(|observation| observation.body.as_str()),
        Some("a row 0"),
        "the session's own rowid must be readable"
    );

    // The attack: session A's legitimate snapshot handed session B's rowid.
    let foreign = store
        .reader
        .read_session_observations_in_scope(ws, proj, session_a, move |snapshot| {
            snapshot.row_by_rowid(rowid_b)
        })
        .await
        .unwrap();
    assert!(
        foreign.is_none(),
        "a foreign session's rowid must be refused by the session-scoped fetch"
    );

    // And the mirror: session B's snapshot handed session A's rowid.
    let foreign_mirror = store
        .reader
        .read_session_observations_in_scope(ws, proj, session_b, move |snapshot| {
            snapshot.row_by_rowid(rowid_a)
        })
        .await
        .unwrap();
    assert!(
        foreign_mirror.is_none(),
        "the refusal must hold in both directions"
    );
}

/// GHSA-xfgc-hc4c-wj7h: a session can cross repositories mid-flight, holding
/// observations in more than one `(workspace_id, project_id)`. A snapshot
/// bound to one scope must read only that scope's rows — the gate passes for
/// either scope (both hold rows), so if the snapshot queries did not also
/// filter by scope a consolidation resolved to project A would publish
/// project B's prompts, tool names and bodies into A's page. This exercises
/// every snapshot reader and asserts the restricted scope's content is
/// invisible, with the restricted scope's own read as the legitimate control
/// that proves the filter partitions rather than blanket-denies. Bites: with
/// the `workspace_id`/`project_id` predicates removed from the snapshot
/// queries, the `does not leak` assertions fail.
#[tokio::test]
async fn a_crossed_repository_session_snapshot_reads_only_its_scope() {
    use ai_memory_core::{NewObservation, ObservationKind, Sanitized, Sanitizer};
    use ai_memory_store::ObservationOrder;

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store.writer.get_or_create_workspace("acme").await.unwrap();
    let home = store
        .writer
        .get_or_create_project(ws, "home", None)
        .await
        .unwrap();
    let restricted = store
        .writer
        .get_or_create_project(ws, "restricted", None)
        .await
        .unwrap();
    // The session row anchors in `home`; it crosses into `restricted`
    // mid-flight, so both projects hold rows under one session id.
    let session = open_session(&store, ws, home, AgentKind::Codex).await;
    let sanitizer = Sanitizer::builtin();
    let insert = |proj: ProjectId, kind: ObservationKind, title: &str, body: &str| {
        let obs = Sanitized::new(
            NewObservation {
                occurred_at: None,
                session_id: session,
                workspace_id: ws,
                project_id: proj,
                kind,
                extension: None,
                source_event: None,
                title: title.into(),
                body: body.into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
            &sanitizer,
        );
        store.writer.insert_observation(obs)
    };
    insert(
        home,
        ObservationKind::UserPrompt,
        "alpha prompt",
        "alpha body",
    )
    .await
    .unwrap();
    insert(home, ObservationKind::PostToolUse, "alpha-tool", "tool ran")
        .await
        .unwrap();
    insert(
        restricted,
        ObservationKind::UserPrompt,
        "SECRET restricted prompt",
        "restricted body must not leak",
    )
    .await
    .unwrap();
    insert(
        restricted,
        ObservationKind::PostToolUse,
        "secret-tool",
        "secret tool body",
    )
    .await
    .unwrap();

    // Read the whole snapshot through the `home` scope.
    let home_view = store
        .reader
        .read_session_observations_in_scope(ws, home, session, |snap| {
            let summary = snap.kind_summary()?;
            let totals = snap.projection_totals()?;
            let tools = snap.tool_titles()?;
            let prompts = snap.prompt_titles(10, 10)?;
            let first = snap.first_lines(10)?;
            let mut scanned_titles = Vec::new();
            let mut scanned_bodies = Vec::new();
            snap.scan(ObservationOrder::Asc, &[], None, |o| {
                scanned_titles.push(o.title.clone());
                scanned_bodies.push(o.body.clone());
                None::<()>
            })?;
            let mut rowid_titles = Vec::new();
            snap.each_row_with_rowid(|_rowid, o| {
                rowid_titles.push(o.title.clone());
                true
            })?;
            Ok((
                summary,
                totals,
                tools,
                prompts,
                first,
                scanned_titles,
                scanned_bodies,
                rowid_titles,
            ))
        })
        .await
        .unwrap();
    let (summary, totals, tools, prompts, first, scanned_titles, scanned_bodies, rowid_titles) =
        home_view;

    assert_eq!(
        summary.total, 2,
        "only the home scope's two rows are counted"
    );
    assert_eq!(
        summary.prompts, 1,
        "only the home scope's prompt is counted"
    );
    assert_eq!(totals.total, 2);
    assert!(
        tools.titles.iter().all(|t| t != "secret-tool"),
        "a restricted-scope tool name must not leak: {tools:?}"
    );
    assert!(
        tools.titles.contains(&"alpha-tool".to_string()),
        "the home scope's own tool name is the control"
    );
    assert_eq!(prompts.total, 1);
    assert_eq!(prompts.first, vec!["alpha prompt".to_string()]);
    let everything: Vec<String> = scanned_titles
        .iter()
        .chain(scanned_bodies.iter())
        .chain(first.iter().map(|l| &l.title))
        .chain(rowid_titles.iter())
        .cloned()
        .collect();
    assert!(
        everything
            .iter()
            .all(|s| !s.contains("SECRET") && !s.contains("restricted body") && s != "secret-tool"),
        "no restricted-scope title or body may surface through any snapshot reader: {everything:?}"
    );
    assert!(
        scanned_bodies.contains(&"alpha body".to_string()),
        "the home scope's own body is the control"
    );

    // Legitimate control: the restricted scope's own snapshot sees exactly its
    // own rows — the filter partitions the session, it does not blanket-deny.
    let restricted_view = store
        .reader
        .read_session_observations_in_scope(ws, restricted, session, |snap| {
            let summary = snap.kind_summary()?;
            let prompts = snap.prompt_titles(10, 10)?;
            Ok((summary.total, summary.prompts, prompts.first))
        })
        .await
        .unwrap();
    assert_eq!(
        restricted_view.0, 2,
        "the restricted scope sees its own rows"
    );
    assert_eq!(restricted_view.1, 1);
    assert_eq!(
        restricted_view.2,
        vec!["SECRET restricted prompt".to_string()],
        "the restricted scope reads its own prompt (and only through its own grant)"
    );
}

/// The one thing a snapshot reports past its own scope is a number. A crossed
/// session's digest holds only the snapshot's rows, but the idle end's stamp
/// and `ended_observation_count` count every row of the session, so the stamp
/// needs the whole session's count from the digest's own snapshot. The scoped
/// summary is the control that the rows stay partitioned, and another
/// session's row must not be counted.
#[tokio::test]
async fn a_crossed_session_snapshot_counts_the_whole_session_as_a_number_only() {
    use ai_memory_core::{NewObservation, ObservationKind, Sanitized, Sanitizer};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store.writer.get_or_create_workspace("acme").await.unwrap();
    let home = store
        .writer
        .get_or_create_project(ws, "home", None)
        .await
        .unwrap();
    let elsewhere = store
        .writer
        .get_or_create_project(ws, "elsewhere", None)
        .await
        .unwrap();
    let session = open_session(&store, ws, home, AgentKind::Codex).await;
    let unrelated = open_session(&store, ws, home, AgentKind::Codex).await;
    let sanitizer = Sanitizer::builtin();
    for (sid, proj) in [
        (session, home),
        (session, home),
        (session, elsewhere),
        (unrelated, home),
    ] {
        let obs = Sanitized::new(
            NewObservation {
                occurred_at: None,
                session_id: sid,
                workspace_id: ws,
                project_id: proj,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "prompt".into(),
                body: "body".into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
            &sanitizer,
        );
        store.writer.insert_observation(obs).await.unwrap();
    }

    let from_home = store
        .reader
        .read_session_observations(ws, home, session, |snap| {
            Ok((
                snap.kind_summary()?.total,
                snap.whole_session_observation_count()?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(
        from_home,
        (2, 3),
        "the summary stays in the snapshot's scope, the generation count does not"
    );
    let from_elsewhere = store
        .reader
        .read_session_observations_in_scope(ws, elsewhere, session, |snap| {
            Ok((
                snap.kind_summary()?.total,
                snap.whole_session_observation_count()?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(
        from_elsewhere,
        (1, 3),
        "the same count from the other scope"
    );
}

/// A session's harness-reported name titles its rule-based page (#2805), but
/// only from the scope the session belongs to (#1948): a snapshot opened
/// through the observations of a project the session crossed into reads no
/// label, so that project's page never carries the home project's name.
#[tokio::test]
async fn a_crossed_session_snapshot_reads_no_session_name_from_another_scope() {
    use ai_memory_core::{
        NewObservation, ObservationKind, Sanitized, Sanitizer, SessionDisplayName,
    };

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store.writer.get_or_create_workspace("acme").await.unwrap();
    let home = store
        .writer
        .get_or_create_project(ws, "home", None)
        .await
        .unwrap();
    let elsewhere = store
        .writer
        .get_or_create_project(ws, "elsewhere", None)
        .await
        .unwrap();
    let session = SessionId::new();
    let sanitizer = Sanitizer::builtin();
    let prompt = |proj| {
        Sanitized::new(
            NewObservation {
                occurred_at: None,
                session_id: session,
                workspace_id: ws,
                project_id: proj,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "prompt".into(),
                body: "body".into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
            &sanitizer,
        )
    };
    store
        .writer
        .admit_hook_session_event_with_name(
            NewSession {
                id: session,
                workspace_id: ws,
                project_id: home,
                agent_kind: AgentKind::OpenCode,
                cwd: None,
                actor_user: None,
                occurred_at: None,
                origin: None,
                lineage: None,
            },
            prompt(home),
            OwnerFilter::Any,
            None,
            None,
            Some(SessionDisplayName {
                name: "Home thread".into(),
                updated_ns: 1,
            }),
        )
        .await
        .unwrap();
    store
        .writer
        .insert_observation(prompt(elsewhere))
        .await
        .unwrap();

    // Violation: the project the session crossed into opens a snapshot from
    // its own observations, and must not read the home project's label.
    let from_elsewhere = store
        .reader
        .read_session_observations_in_scope(ws, elsewhere, session, |snap| snap.display_name())
        .await
        .unwrap();
    assert_eq!(from_elsewhere, None, "another scope reads no session name");

    // Control: the session's own scope reads it.
    let from_home = store
        .reader
        .read_session_observations(ws, home, session, |snap| snap.display_name())
        .await
        .unwrap();
    assert_eq!(from_home.as_deref(), Some("Home thread"));
}

fn page(ws: WorkspaceId, proj: ProjectId, path: &str, title: &str, body: &str) -> NewPage {
    NewPage {
        workspace_id: ws,
        project_id: proj,
        path: PagePath::new(path).unwrap(),
        title: title.into(),
        body: body.into(),
        tier: Tier::Semantic,
        frontmatter_json: serde_json::json!({}),
        pinned: false,
        links: Vec::new(),
        author_id: None,
        expires_at: None,
        entities: Vec::new(),
        evidence: Vec::new(),
        trust_class: None,
    }
}

/// #986 slice 2 under invariant #16: two harnesses edit one page from the
/// same version with a precondition. Exactly one wins; the loser writes
/// nothing, and the version both started from stays reachable as superseded.
/// Without the in-transaction check both would supersede it and the first
/// winner's text would be buried under the second.
#[tokio::test]
async fn conditional_writers_on_one_base_exactly_one_wins_and_nothing_is_destroyed() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "shared", None)
        .await
        .unwrap();
    let base = store
        .writer
        .upsert_page(page(ws, proj, "notes/plan.md", "Plan", "# Plan\n\nbase"))
        .await
        .unwrap();

    let (a, b) = tokio::join!(
        store.writer.upsert_page_if(
            page(
                ws,
                proj,
                "notes/plan.md",
                "Plan",
                "# Plan\n\nfrom harness A"
            ),
            PagePrecondition::Latest(base),
        ),
        store.writer.upsert_page_if(
            page(
                ws,
                proj,
                "notes/plan.md",
                "Plan",
                "# Plan\n\nfrom harness B"
            ),
            PagePrecondition::Latest(base),
        ),
    );
    let outcomes = [a.unwrap(), b.unwrap()];
    let winners: Vec<_> = outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            ConditionalUpsert::Upserted(id) => Some(*id),
            ConditionalUpsert::Mismatch { .. } => None,
        })
        .collect();
    assert_eq!(winners.len(), 1, "{outcomes:?}");
    assert!(
        outcomes.contains(&ConditionalUpsert::Mismatch {
            current: Some(winners[0])
        }),
        "the loser is told the winner's version: {outcomes:?}"
    );

    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    let rows: Vec<(String, i64)> = conn
        .prepare(
            "SELECT body, is_latest FROM pages WHERE path = 'notes/plan.md' ORDER BY created_at",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        rows.len(),
        2,
        "base plus one winner, no loser row: {rows:?}"
    );
    assert_eq!((rows[0].0.as_str(), rows[0].1), ("# Plan\n\nbase", 0));
    assert_eq!(rows[1].1, 1);

    // A precondition naming no page, against an existing page, writes nothing.
    assert_eq!(
        store
            .writer
            .upsert_page_if(
                page(ws, proj, "notes/plan.md", "Plan", "# Plan\n\nfresh"),
                PagePrecondition::Absent,
            )
            .await
            .unwrap(),
        ConditionalUpsert::Mismatch {
            current: Some(winners[0])
        }
    );
}

/// #1033 under invariant #16: two operators on two clones of one repository,
/// in folders named differently, use the default `path` style and capture at
/// the same time. They must land in one project — the same name and the same row —
/// so each reads what the other writes; a race must not split the repository.
#[tokio::test]
async fn two_operators_on_two_clones_of_one_repository_share_its_path_named_project() {
    use ai_memory_core::repository_identity::{IdentitySource, IdentityStyle, RepositoryIdentity};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("acme".to_string())
        .await
        .unwrap();
    let repo = RepositoryIdentity {
        identity: "github.com/acme/api".into(),
        source: IdentitySource::GitRemote,
    };
    let clone = |folder: &'static str, path: &'static str| {
        let writer = store.writer.clone();
        let repo = repo.clone();
        async move {
            writer
                .resolve_project_by_identity_for_capture(
                    ws,
                    repo,
                    IdentityStyle::Path,
                    folder,
                    Some(path.to_owned()),
                    None,
                    None,
                )
                .await
                .unwrap()
                .0
        }
    };
    let (alice, bob) = tokio::join!(
        clone("api", "/home/alice/src/api"),
        clone("api-main", "/srv/bob/worktrees/api-main"),
    );
    assert_eq!(alice, bob, "two clones of one repository share one project");
    assert_eq!(
        store
            .reader
            .find_project(ws, "acme-api".into())
            .await
            .unwrap(),
        Some(alice)
    );
    for folder in ["api", "api-main"] {
        assert!(
            store
                .reader
                .find_project(ws, folder.into())
                .await
                .unwrap()
                .is_none(),
            "no per-folder fragment for {folder}"
        );
    }

    store
        .writer
        .upsert_page(page(ws, alice, "notes/shared.md", "Shared", "alice's note"))
        .await
        .unwrap();
    let seen = store
        .reader
        .page_body_by_ids(ws, bob, "notes/shared.md")
        .await
        .unwrap()
        .expect("bob reads alice's page in the shared project");
    assert!(seen.body.contains("alice's note"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_operators_promote_two_clone_keys_to_one_uuid_without_moving_active_pointers() {
    use ai_memory_core::repository_identity::{IdentitySource, IdentityStyle, RepositoryIdentity};
    use ai_memory_core::{ActiveProject, ActiveProjectMode, ActorKey};
    use ai_memory_store::{ProjectPrincipal, ScopeResolver};
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("acme".to_string())
        .await
        .unwrap();
    let repo = RepositoryIdentity {
        identity: "github.com/acme/api".into(),
        source: IdentitySource::GitRemote,
    };
    store
        .writer
        .set_new_project_mode(ai_memory_store::AccessMode::Restricted)
        .await
        .unwrap();
    let project = store
        .writer
        .resolve_project_by_identity(
            ws,
            repo,
            IdentityStyle::HostPath,
            "api",
            Some("/home/alice/api".into()),
            None,
            None,
        )
        .await
        .unwrap()
        .0;
    let alice = store
        .writer
        .create_human_user(
            NewUser {
                username: "alice-promotion".into(),
                name: None,
                email: None,
            },
            ai_memory_core::UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    let bob = store
        .writer
        .create_human_user(
            NewUser {
                username: "bob-promotion".into(),
                name: None,
                email: None,
            },
            ai_memory_core::UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    let active = ActiveProject::with_config(
        ActiveProjectMode::PerActor,
        Duration::from_secs(60),
        ai_memory_core::DEFAULT_MAX_ENTRIES,
    );
    let alice_actor = ActorKey {
        user: Some("user:alice-promotion".into()),
        session_id: Some("alice-clone".into()),
    };
    let bob_actor = ActorKey {
        user: Some("user:bob-promotion".into()),
        session_id: Some("bob-clone".into()),
    };
    active.set_for(&alice_actor, ws, project, false);
    active.set_for(&bob_actor, ws, project, false);
    store
        .writer
        .grant_memory(alice, project, ai_memory_store::GrantLevel::Write, None)
        .await
        .unwrap();
    store
        .writer
        .grant_memory(bob, project, ai_memory_store::GrantLevel::Read, None)
        .await
        .unwrap();
    let resolve = |viewer, actor: ActorKey| {
        let reader = store.reader.clone();
        let writer = store.writer.clone();
        let active = active.clone();
        async move {
            ScopeResolver::new(&reader, ws, project)
                .with_writer(&writer)
                .with_active_project(&active)
                .with_project_authz(ProjectPrincipal::user(viewer), true)
                .resolve_write_args(Some("acme"), Some("acme-api"), &actor)
                .await
        }
    };
    let (alice_scope, bob_write) = tokio::join!(
        resolve(alice, alice_actor.clone()),
        resolve(bob, bob_actor.clone())
    );
    let alice_scope = alice_scope.unwrap();
    assert!(bob_write.unwrap_err().is_forbidden());
    let bob_scope = ScopeResolver::new(&store.reader, ws, project)
        .with_active_project(&active)
        .with_project_authz(ProjectPrincipal::user(bob), true)
        .resolve_read_args(Some("acme"), Some("api"), &bob_actor)
        .await
        .unwrap();
    assert_eq!(alice_scope.scope.project_id, project);
    assert_eq!(bob_scope.project_id, project);
    assert_eq!(active.get_for(&alice_actor), Some((ws, project)));
    assert_eq!(active.get_for(&bob_actor), Some((ws, project)));

    let mut authored = page(
        ws,
        alice_scope.scope.project_id,
        "notes/promoted.md",
        "Promoted",
        "alice wrote after promotion",
    );
    authored.author_id = Some(alice);
    store.writer.upsert_page(authored).await.unwrap();
    let shared = store
        .reader
        .page_body_by_ids(ws, bob_scope.project_id, "notes/promoted.md")
        .await
        .unwrap()
        .unwrap();
    assert!(shared.body.contains("alice wrote after promotion"));
}

/// #2680: an unscoped write carrying a `cwd` must land in the project that
/// cwd belongs to, not in whatever project the actor's active-project pointer
/// last resolved to. A static client (Claude Code after a `/clear`) forwards no
/// lifecycle session id, so the pointer can still name a stale `/tmp` project;
/// before this fix the manual `memory_handoff_begin` baton landed there and the
/// repo's own SessionStart, which lists handoffs per project, never saw it.
#[tokio::test]
async fn an_unscoped_write_with_cwd_lands_in_the_cwds_project_not_a_stale_pointer() {
    use ai_memory_core::repository_identity::{IdentitySource, IdentityStyle, RepositoryIdentity};
    use ai_memory_core::{ActiveProject, ActiveProjectMode, ActorKey};
    use ai_memory_store::ScopeResolver;
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("acme".to_string())
        .await
        .unwrap();
    let make = |ident: &'static str, name: &'static str, repo: &'static str| {
        let writer = store.writer.clone();
        async move {
            writer
                .resolve_project_by_identity(
                    ws,
                    RepositoryIdentity {
                        identity: ident.into(),
                        source: IdentitySource::GitRemote,
                    },
                    IdentityStyle::HostPath,
                    name,
                    Some(repo.into()),
                    None,
                    None,
                )
                .await
                .unwrap()
                .0
        }
    };
    // The stale pointer target and the project the cwd actually belongs to.
    let stale = make("github.com/acme/scratch", "scratch", "/work/scratch").await;
    let repo_b = make("github.com/acme/repo-b", "repo-b", "/work/repo-b").await;

    let active = ActiveProject::with_config(
        ActiveProjectMode::PerActor,
        Duration::from_secs(60),
        ai_memory_core::DEFAULT_MAX_ENTRIES,
    );
    let actor = ActorKey {
        user: Some("user:cleared".into()),
        session_id: None,
    };
    // Pointer resolves to the stale scratch project (the /clear hazard).
    active.set_for(&actor, ws, stale, false);

    let resolver = || {
        ScopeResolver::new(&store.reader, ws, stale)
            .with_writer(&store.writer)
            .with_active_project(&active)
    };

    // cwd inside repo-b wins over the stale pointer.
    let resolved = resolver()
        .resolve_write_args_with_cwd(None, None, &actor, Some("/work/repo-b/src"))
        .await
        .unwrap();
    assert_eq!(
        resolved.scope.project_id, repo_b,
        "an unscoped write with a repo-b cwd must land in repo-b, not the stale pointer"
    );

    // Control: with no cwd, the pointer still decides (behaviour unchanged).
    let pointer_only = resolver()
        .resolve_write_args_with_cwd(None, None, &actor, None)
        .await
        .unwrap();
    assert_eq!(
        pointer_only.scope.project_id, stale,
        "without a cwd the active-project pointer still resolves the write"
    );

    // A cwd that matches no project's repo_path falls back to the pointer.
    let unmatched = resolver()
        .resolve_write_args_with_cwd(None, None, &actor, Some("/elsewhere/none"))
        .await
        .unwrap();
    assert_eq!(
        unmatched.scope.project_id, stale,
        "a cwd matching no repo_path falls back to the pointer"
    );
}

/// #2680 fail-closed: a `cwd` that resolves to two distinct scopes (the same
/// path checked out as a project in two workspaces) must refuse rather than
/// silently pick one, so the unscoped-write cwd path can never cross a project
/// boundary by guessing.
#[tokio::test]
async fn an_unscoped_write_cwd_matching_two_scopes_fails_closed() {
    use ai_memory_core::repository_identity::{IdentitySource, IdentityStyle, RepositoryIdentity};
    use ai_memory_core::{ActiveProject, ActiveProjectMode, ActorKey};
    use ai_memory_store::{ScopeResolutionError, ScopeResolver};
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let default_ws = store
        .writer
        .get_or_create_workspace("acme".to_string())
        .await
        .unwrap();
    let other_ws = store
        .writer
        .get_or_create_workspace("beta".to_string())
        .await
        .unwrap();
    let mk = |ws, ident: &'static str, name: &'static str, repo: &'static str| {
        let writer = store.writer.clone();
        async move {
            writer
                .resolve_project_by_identity(
                    ws,
                    RepositoryIdentity {
                        identity: ident.into(),
                        source: IdentitySource::GitRemote,
                    },
                    IdentityStyle::HostPath,
                    name,
                    Some(repo.into()),
                    None,
                    None,
                )
                .await
                .unwrap()
                .0
        }
    };
    // Same checkout path, two workspaces: a genuinely ambiguous cwd.
    let in_default = mk(
        default_ws,
        "github.com/acme/shared",
        "shared",
        "/work/shared",
    )
    .await;
    let in_other = mk(other_ws, "github.com/beta/shared", "shared", "/work/shared").await;
    assert_ne!(in_default, in_other);

    let active = ActiveProject::with_config(
        ActiveProjectMode::PerActor,
        Duration::from_secs(60),
        ai_memory_core::DEFAULT_MAX_ENTRIES,
    );
    let actor = ActorKey {
        user: Some("user:ambiguous".into()),
        session_id: None,
    };
    // Pointer in the OTHER workspace, so both it and the default are searched.
    active.set_for(&actor, other_ws, in_other, false);

    let err = ScopeResolver::new(&store.reader, default_ws, in_default)
        .with_writer(&store.writer)
        .with_active_project(&active)
        .resolve_write_args_with_cwd(None, None, &actor, Some("/work/shared/pkg"))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ScopeResolutionError::AmbiguousUnscopedWrite,
        "a cwd resolving to two scopes must fail closed"
    );
}

/// The collaboration guarantee, and the reason a team can use one server:
/// what Alice writes, Carol reads.
///
/// `pages.author_id` exists for attribution and must never become a read
/// filter. If it ever does, this fails — and a team silently stops sharing
/// knowledge while every single-user test still passes.
#[tokio::test]
async fn one_operators_page_is_readable_by_another_in_the_same_project() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    store
        .writer
        .upsert_page(page(
            ws,
            proj,
            "decisions/0001.md",
            "Chose SQLite",
            "We picked SQLite for the derived index.",
        ))
        .await
        .unwrap();

    // Carol's read of the same project: no owner coordinate involved.
    let hits = store
        .reader
        .search_pages("SQLite".to_string(), 10, None)
        .await
        .unwrap();

    assert!(
        hits.iter().any(|h| h.path.as_str() == "decisions/0001.md"),
        "a page written in this project must be visible to any operator \
         reading it; got {:?}",
        hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>()
    );

    // …and readable in full, not just rankable.
    let body = store
        .reader
        .page_body_by_ids(ws, proj, "decisions/0001.md")
        .await
        .unwrap()
        .expect("the page resolves by path for any reader");
    assert!(body.body.contains("We picked SQLite"));
}

/// The stronger form of the collaboration guarantee: the existing sibling
/// test writes with `author_id: None`, so it cannot tell an "authored pages
/// are private" regression from a genuine bug — a filter keyed on the
/// caller's identity would happily let a NULL-authored page through. This
/// stamps a real, non-null `author_id` (operator A) and asserts operator B —
/// a *different* identity, reading with no owner coordinate at all, exactly
/// as `search_pages_for_project` and `page_body_by_ids` are shaped — still
/// sees the page in full, through both the search path and the direct-body
/// path. `pages.author_id` is attribution, never a read filter.
#[tokio::test]
async fn an_authored_page_is_readable_by_a_different_operator_via_search_and_body() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let operator_a = store
        .writer
        .create_human_user(
            NewUser {
                username: "operator-a".into(),
                name: Some("Operator A".into()),
                email: Some("operator-a@example.com".into()),
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();

    store
        .writer
        .upsert_page(NewPage {
            author_id: Some(operator_a),
            ..page(
                ws,
                proj,
                "decisions/0002.md",
                "Chose SQLite Again",
                "We picked SQLite for the derived index, authored by operator A.",
            )
        })
        .await
        .unwrap();

    // Operator B's read: no owner coordinate passed anywhere, because none of
    // these signatures accept one — that absence IS the invariant.
    let hits = store
        .reader
        .search_pages_for_project(ws, proj, "SQLite Again".to_string(), 10, None)
        .await
        .unwrap();
    assert!(
        hits.iter().any(|h| h.path.as_str() == "decisions/0002.md"),
        "an authored page must be visible to a different operator's search; \
         got {:?}",
        hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>()
    );

    let body = store
        .reader
        .page_body_by_ids(ws, proj, "decisions/0002.md")
        .await
        .unwrap()
        .expect("a different operator can still resolve the page by path");
    assert!(body.body.contains("authored by operator A"));
}

/// Two harnesses editing the same page keep both versions.
///
/// The latest write wins the `is_latest` flag — there is no merge, and none is
/// claimed — but the superseded version stays reachable through the chain.
/// "Last write wins" must never mean "the other version is gone".
#[tokio::test]
async fn concurrent_writes_to_one_path_supersede_rather_than_destroy() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let first = store
        .writer
        .upsert_page(page(ws, proj, "notes/shared.md", "Shared", "alice's text"))
        .await
        .unwrap();
    let second = store
        .writer
        .upsert_page(page(ws, proj, "notes/shared.md", "Shared", "carol's text"))
        .await
        .unwrap();

    assert_ne!(first, second, "a divergent write creates a new version");

    let latest = store
        .reader
        .page_body_by_ids(ws, proj, "notes/shared.md")
        .await
        .unwrap()
        .expect("the path still resolves");
    assert!(
        latest.body.contains("carol's text"),
        "the later write is the latest version"
    );

    let latest_id = store
        .reader
        .latest_page_id_by_ids(ws, proj, "notes/shared.md".to_string())
        .await
        .unwrap()
        .expect("a latest version exists");
    assert_eq!(latest_id, second, "the later write holds is_latest");

    // The overwritten version is still a row, reachable by its own id.
    let earlier_survives = store
        .reader
        .with_conn(move |conn| {
            let body: String = conn.query_row(
                "SELECT body FROM pages WHERE id = ?1",
                rusqlite::params![&first.as_bytes()[..]],
                |r| r.get(0),
            )?;
            Ok(body)
        })
        .await
        .unwrap();
    assert!(
        earlier_survives.contains("alice's text"),
        "the overwritten version must survive in the supersession chain, \
         not be destroyed"
    );
}

/// The history readers behind the web page-history view: every version at a
/// path, the overwritten one included, and nothing from another project or
/// workspace at the same path. A foreign version id reads as `None`, the
/// same as an unknown one.
#[tokio::test]
async fn page_history_keeps_the_overwritten_version_and_stays_in_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let sibling = store
        .writer
        .get_or_create_project(ws, "sibling".to_string(), None)
        .await
        .unwrap();
    let far_ws = store
        .writer
        .get_or_create_workspace("far".to_string())
        .await
        .unwrap();
    let far = store
        .writer
        .get_or_create_project(far_ws, "shared-app".to_string(), None)
        .await
        .unwrap();
    let path = "notes/shared.md";
    let first = store
        .writer
        .upsert_page(page(ws, proj, path, "Shared", "alice's text"))
        .await
        .unwrap();
    let second = store
        .writer
        .upsert_page(page(ws, proj, path, "Shared", "carol's text"))
        .await
        .unwrap();
    let foreign = store
        .writer
        .upsert_page(page(ws, sibling, path, "Shared", "sibling text"))
        .await
        .unwrap();
    let far_id = store
        .writer
        .upsert_page(page(far_ws, far, path, "Shared", "far text"))
        .await
        .unwrap();

    let mut candidates = Vec::new();
    store
        .reader
        .visit_decay_candidates(ws, proj, |page| candidates.push(page.id))
        .await
        .unwrap();
    assert_eq!(
        candidates,
        [second],
        "only the current version in this scope"
    );

    let history = store
        .reader
        .page_versions(ws, proj, path.to_string(), 50, 0)
        .await
        .unwrap();
    assert_eq!(history.total, 2);
    let ids: Vec<_> = history.versions.iter().map(|v| v.id).collect();
    assert_eq!(
        ids,
        [second, first],
        "newest first, the overwritten one kept"
    );
    assert_eq!(history.versions[0].supersedes, Some(first));
    assert!(history.versions[0].is_latest && !history.versions[1].is_latest);

    let body = |version| {
        let reader = store.reader.clone();
        async move {
            reader
                .page_version_body(ws, proj, path.to_string(), version)
                .await
                .unwrap()
        }
    };
    assert!(body(first).await.unwrap().body.contains("alice's text"));
    assert_eq!(body(second).await.unwrap().supersedes, Some(first));
    assert!(body(foreign).await.is_none(), "a sibling project's version");
    assert!(body(far_id).await.is_none(), "another workspace's version");
    assert!(
        store
            .reader
            .page_version_body(ws, proj, "notes/other.md".to_string(), first)
            .await
            .unwrap()
            .is_none(),
        "a version under a path it does not belong to"
    );
}

/// The batched path-existence probe the consolidation link guard validates
/// proposed cross-scope wikilinks against (#1218): it reports exactly the
/// paths with a latest row, in any input order, and never invents one.
#[tokio::test]
async fn existing_latest_paths_reports_exactly_the_live_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    store
        .writer
        .upsert_page(page(ws, proj, "notes/real.md", "Real", "a real page"))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(ws, proj, "decisions/adr.md", "ADR", "a decision"))
        .await
        .unwrap();

    let mut found = store
        .reader
        .existing_latest_paths(
            ws,
            proj,
            vec![
                "notes/missing.md".to_string(),
                "decisions/adr.md".to_string(),
                "notes/real.md".to_string(),
                // A duplicate must not double-report.
                "notes/real.md".to_string(),
            ],
        )
        .await
        .unwrap();
    found.sort();
    assert_eq!(found, vec!["decisions/adr.md", "notes/real.md"]);

    // A superseded path still counts: the latest version is the one a link
    // resolves to.
    store
        .writer
        .upsert_page(page(ws, proj, "notes/real.md", "Real", "rewritten"))
        .await
        .unwrap();
    let found = store
        .reader
        .existing_latest_paths(ws, proj, vec!["notes/real.md".to_string()])
        .await
        .unwrap();
    assert_eq!(found, vec!["notes/real.md"]);

    // A foreign scope never sees this project's pages.
    let other_proj = store
        .writer
        .get_or_create_project(ws, "other-app".to_string(), None)
        .await
        .unwrap();
    let found = store
        .reader
        .existing_latest_paths(ws, other_proj, vec!["notes/real.md".to_string()])
        .await
        .unwrap();
    assert!(found.is_empty());

    // Empty input is a no-op, not an error.
    let found = store
        .reader
        .existing_latest_paths(ws, proj, Vec::new())
        .await
        .unwrap();
    assert!(found.is_empty());

    // An expired page is never reported as live.
    let mut expired = page(ws, proj, "notes/expired.md", "Expired", "expired page");
    expired.expires_at = Some(jiff::Timestamp::from_second(1).unwrap());
    store.writer.upsert_page(expired).await.unwrap();

    let mut future_exp = page(ws, proj, "notes/future.md", "Future", "future page");
    future_exp.expires_at = Some(jiff::Timestamp::from_second(4_102_444_800).unwrap());
    store.writer.upsert_page(future_exp).await.unwrap();

    let mut found = store
        .reader
        .existing_latest_paths(
            ws,
            proj,
            vec![
                "notes/expired.md".to_string(),
                "notes/future.md".to_string(),
            ],
        )
        .await
        .unwrap();
    found.sort();
    assert_eq!(found, vec!["notes/future.md"]);
}

/// The link guard's path probe is no existence oracle for a restricted
/// project (#1218): a restricted target reports nothing whether or not the
/// path exists, so a link that survives consolidation tells a reader of the
/// source page nothing about a project they may not read. Reopening the
/// project is the control: the same probe then sees the page.
#[tokio::test]
async fn existing_latest_paths_reports_nothing_for_a_restricted_project() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, _proj) = scope(&store).await;
    let secret = store
        .writer
        .get_or_create_project(ws, "secret-app".to_string(), None)
        .await
        .unwrap();
    store
        .writer
        .upsert_page(page(ws, secret, "notes/plan.md", "Plan", "private plan"))
        .await
        .unwrap();
    let probe = || {
        store.reader.existing_latest_paths(
            ws,
            secret,
            vec!["notes/plan.md".to_string(), "notes/absent.md".to_string()],
        )
    };

    store
        .writer
        .set_access_mode(secret, ai_memory_store::AccessMode::Restricted)
        .await
        .unwrap();
    assert!(
        probe().await.unwrap().is_empty(),
        "a restricted project must answer the same for a real and an absent path"
    );

    store
        .writer
        .set_access_mode(secret, ai_memory_store::AccessMode::Open)
        .await
        .unwrap();
    assert_eq!(probe().await.unwrap(), vec!["notes/plan.md"]);
}

/// The title probe consolidation repoints `[[Title]]` wikilinks with
/// (#2869): it matches titles case-insensitively, reports every page that
/// carries one (the caller treats two as ambiguous), and never answers from
/// another project, an expired page or a restricted project.
#[tokio::test]
async fn latest_paths_by_titles_stays_inside_the_project() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let other = store
        .writer
        .get_or_create_project(ws, "other-app".to_string(), None)
        .await
        .unwrap();
    for (project, path, title) in [
        (proj, "procedures/rotate-logs.md", "Rotate service logs"),
        (proj, "notes/a.md", "Twin"),
        (proj, "notes/b.md", "Twin"),
        (other, "notes/foreign.md", "Foreign plan"),
    ] {
        store
            .writer
            .upsert_page(page(ws, project, path, title, "body"))
            .await
            .unwrap();
    }
    let mut expired = page(ws, proj, "notes/expired.md", "Expired note", "gone");
    expired.expires_at = Some(jiff::Timestamp::from_second(1).unwrap());
    store.writer.upsert_page(expired).await.unwrap();

    let probe = |project| {
        store.reader.latest_paths_by_titles(
            ws,
            project,
            vec![
                "rotate SERVICE logs".to_string(),
                "Twin".to_string(),
                "Foreign plan".to_string(),
                "Expired note".to_string(),
                "Absent".to_string(),
            ],
        )
    };
    assert_eq!(
        probe(proj).await.unwrap(),
        vec![
            ("Twin".to_string(), "notes/a.md".to_string()),
            ("Twin".to_string(), "notes/b.md".to_string()),
            (
                "Rotate service logs".to_string(),
                "procedures/rotate-logs.md".to_string()
            ),
        ]
    );
    // The other project's page is only visible from its own project.
    assert_eq!(
        probe(other).await.unwrap(),
        vec![("Foreign plan".to_string(), "notes/foreign.md".to_string())]
    );

    store
        .writer
        .set_access_mode(proj, ai_memory_store::AccessMode::Restricted)
        .await
        .unwrap();
    assert!(probe(proj).await.unwrap().is_empty());
    assert!(
        store
            .reader
            .latest_paths_by_titles(ws, proj, Vec::new())
            .await
            .unwrap()
            .is_empty()
    );
}

/// Re-writing identical content must not churn a new version.
///
/// Two harnesses syncing the same file would otherwise manufacture a version
/// per pass and bloat the chain with nothing to show for it.
#[tokio::test]
async fn an_identical_rewrite_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let first = store
        .writer
        .upsert_page(page(ws, proj, "notes/same.md", "Same", "identical body"))
        .await
        .unwrap();
    let again = store
        .writer
        .upsert_page(page(ws, proj, "notes/same.md", "Same", "identical body"))
        .await
        .unwrap();

    assert_eq!(
        first, again,
        "identical content must return the same version, not create one"
    );
}

/// A handoff is a baton: exactly one session takes it.
///
/// The pre-existing unit test asserted only that a second accept does not
/// *error*, which would still pass if the second accept overwrote
/// `accepted_by`. This asserts the property that actually matters — the first
/// accepter keeps it.
#[tokio::test]
async fn a_second_accept_cannot_steal_an_accepted_handoff() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let id = store
        .writer
        .insert_handoff(sanitized(NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            from_session_id: None,
            summary: "pick this up".into(),
            next_steps: Vec::new(),
            open_questions: Vec::new(),
            files_touched: Vec::new(),
            cwd: None,
            owner_user: None,
        }))
        .await
        .unwrap();

    let accept = |agent: AgentKind, session: SessionId| HandoffAcceptance {
        handoff_id: id,
        workspace_id: ws,
        project_id: proj,
        accepting_agent: agent,
        accepting_session: Some(session),
        accepting_user: None,
        owner_filter: OwnerFilter::Any,
        receiving_cwd: None,
    };

    let winner = open_session(&store, ws, proj, AgentKind::Codex).await;
    let loser = open_session(&store, ws, proj, AgentKind::ClaudeCode).await;

    let first = store
        .writer
        .accept_handoff(accept(AgentKind::Codex, winner))
        .await
        .unwrap();
    assert!(first, "the first accept claims the baton");

    let second = store
        .writer
        .accept_handoff(accept(AgentKind::ClaudeCode, loser))
        .await
        .unwrap();
    assert!(
        !second,
        "a second accept must report that it claimed nothing"
    );

    let handoff_bytes = id.as_bytes().to_vec();
    let (accepted_by, accepted_session): (Option<String>, Option<Vec<u8>>) = store
        .reader
        .with_conn(move |conn| {
            Ok(conn.query_row(
                "SELECT accepted_by, accepted_by_session FROM handoffs WHERE id = ?1",
                rusqlite::params![handoff_bytes],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .await
        .unwrap();

    assert_eq!(
        accepted_by.as_deref(),
        Some("codex"),
        "the original accepter must still own the handoff"
    );
    assert_eq!(
        accepted_session.as_deref(),
        Some(&winner.as_bytes()[..]),
        "and the winning session must not have been overwritten by the loser"
    );
}

/// Two parallel sessions in separate Tokio worker threads concurrently race
/// to claim the exact same open handoff baton via `tokio::join!`.
///
/// Invariant: Under genuine multi-threaded concurrency, the single-writer
/// transaction guard (`WHERE state = 'open'`) must ensure that exactly one
/// session claims the baton (`true`) and the loser receives `false`.
/// The winning session's attribution is committed atomically and cannot be
/// overwritten or corrupted by the losing task.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_accept_race_on_single_handoff_yields_exactly_one_winner() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let id = store
        .writer
        .insert_handoff(sanitized(NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            from_session_id: None,
            summary: "concurrent race for the baton".into(),
            next_steps: Vec::new(),
            open_questions: Vec::new(),
            files_touched: Vec::new(),
            cwd: None,
            owner_user: None,
        }))
        .await
        .unwrap();

    let accept = |agent: AgentKind, session: SessionId| HandoffAcceptance {
        handoff_id: id,
        workspace_id: ws,
        project_id: proj,
        accepting_agent: agent,
        accepting_session: Some(session),
        accepting_user: None,
        owner_filter: OwnerFilter::Any,
        receiving_cwd: None,
    };

    let session_a = open_session(&store, ws, proj, AgentKind::Codex).await;
    let session_b = open_session(&store, ws, proj, AgentKind::OpenCode).await;

    let (res_a, res_b) = tokio::join!(
        store
            .writer
            .accept_handoff(accept(AgentKind::Codex, session_a)),
        store
            .writer
            .accept_handoff(accept(AgentKind::OpenCode, session_b)),
    );
    let outcome_a = res_a.unwrap();
    let outcome_b = res_b.unwrap();

    // Invariant: Exactly one must succeed, and the other must be refused.
    assert!(
        (outcome_a && !outcome_b) || (!outcome_a && outcome_b),
        "exactly one session must win the claim; got outcome_a={outcome_a}, outcome_b={outcome_b}"
    );

    let (winner_agent, winner_session, loser_agent, loser_session) = if outcome_a {
        ("codex", session_a, AgentKind::OpenCode, session_b)
    } else {
        ("opencode", session_b, AgentKind::Codex, session_a)
    };

    let handoff_bytes = id.as_bytes().to_vec();
    let (state, accepted_by, accepted_session): (String, Option<String>, Option<Vec<u8>>) = store
        .reader
        .with_conn(move |conn| {
            Ok(conn.query_row(
                "SELECT state, accepted_by, accepted_by_session FROM handoffs WHERE id = ?1",
                rusqlite::params![handoff_bytes],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .await
        .unwrap();

    assert_eq!(
        state, "accepted",
        "the baton state must be transitioned to accepted"
    );
    assert_eq!(
        accepted_by.as_deref(),
        Some(winner_agent),
        "the winner agent must be recorded as accepted_by"
    );
    assert_eq!(
        accepted_session.as_deref(),
        Some(&winner_session.as_bytes()[..]),
        "the winning session id must be recorded in accepted_by_session"
    );

    // Subsequent retry by the loser must be cleanly rejected without modifying anything.
    let retry = store
        .writer
        .accept_handoff(accept(loser_agent, loser_session))
        .await
        .unwrap();
    assert!(
        !retry,
        "subsequent retry by the losing session must return false"
    );
}

/// The receiver named in a claim must be a real session of the claim's own
/// workspace, project and agent kind. A session from a sibling project, from
/// another workspace (even one using the same project name), of a different
/// agent kind, or one that does not exist must be refused with `InvalidState`
/// and must leave the baton open and untouched; a matching receiver still
/// claims it, and nobody can claim it a second time.
#[tokio::test]
async fn handoff_accept_rejects_foreign_or_missing_receiver_session() {
    /// The columns a claim writes, read straight from the row.
    #[derive(Debug, PartialEq)]
    struct ClaimColumns {
        state: HandoffState,
        accepted_by: Option<String>,
        accepted_at: Option<i64>,
        accepted_by_session: Option<Vec<u8>>,
        accepted_by_user: Option<String>,
    }

    async fn claim_columns(store: &Store, id: ai_memory_core::HandoffId) -> ClaimColumns {
        let handoff_bytes = id.as_bytes().to_vec();
        store
            .reader
            .with_conn(move |conn| {
                Ok(conn.query_row(
                    "SELECT state, accepted_by, accepted_at, accepted_by_session, \
                            accepted_by_user \
                     FROM handoffs WHERE id = ?1",
                    rusqlite::params![handoff_bytes],
                    |r| {
                        Ok(ClaimColumns {
                            state: r.get::<_, String>(0)?.parse().unwrap(),
                            accepted_by: r.get(1)?,
                            accepted_at: r.get(2)?,
                            accepted_by_session: r.get(3)?,
                            accepted_by_user: r.get(4)?,
                        })
                    },
                )?)
            })
            .await
            .unwrap()
    }

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let sibling_proj = store
        .writer
        .get_or_create_project(ws, "sibling-app".to_string(), None)
        .await
        .unwrap();
    let rival_ws = store
        .writer
        .get_or_create_workspace("rival".to_string())
        .await
        .unwrap();
    // Same project name as the real one, in another workspace: a lookup by
    // name alone would conflate the two.
    let rival_proj = store
        .writer
        .get_or_create_project(rival_ws, "shared-app".to_string(), None)
        .await
        .unwrap();

    let id = store
        .writer
        .insert_handoff(sanitized(NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            from_session_id: None,
            summary: "pick this up".into(),
            next_steps: Vec::new(),
            open_questions: Vec::new(),
            files_touched: Vec::new(),
            cwd: None,
            owner_user: None,
        }))
        .await
        .unwrap();

    // Every claim names the handoff's own scope and `ClaudeCode`; only the
    // receiver session varies.
    let claim = |session: SessionId| HandoffAcceptance {
        handoff_id: id,
        workspace_id: ws,
        project_id: proj,
        accepting_agent: AgentKind::ClaudeCode,
        accepting_session: Some(session),
        accepting_user: None,
        owner_filter: OwnerFilter::Any,
        receiving_cwd: None,
    };

    let valid = open_session(&store, ws, proj, AgentKind::ClaudeCode).await;
    let other_project = open_session(&store, ws, sibling_proj, AgentKind::ClaudeCode).await;
    let other_workspace = open_session(&store, rival_ws, rival_proj, AgentKind::ClaudeCode).await;
    let wrong_agent = open_session(&store, ws, proj, AgentKind::Codex).await;
    let missing = SessionId::new();

    let open = ClaimColumns {
        state: HandoffState::Open,
        accepted_by: None,
        accepted_at: None,
        accepted_by_session: None,
        accepted_by_user: None,
    };
    assert_eq!(claim_columns(&store, id).await, open, "fixture starts open");

    for (label, receiver) in [
        ("a session of a sibling project", other_project),
        ("a session of another workspace", other_workspace),
        ("a session of a different agent kind", wrong_agent),
        ("a session that does not exist", missing),
    ] {
        let err = store
            .writer
            .accept_handoff(claim(receiver))
            .await
            .expect_err(label);
        assert!(
            matches!(&err, StoreError::InvalidState(_)),
            "{label} must be refused as InvalidState, got {err:?}"
        );
        assert_eq!(
            claim_columns(&store, id).await,
            open,
            "{label} must leave the handoff open and unclaimed"
        );
    }

    // Control: the matching receiver takes the baton.
    assert!(
        store.writer.accept_handoff(claim(valid)).await.unwrap(),
        "a receiver in the handoff's own workspace, project and agent kind claims it"
    );
    let accepted = claim_columns(&store, id).await;
    assert_eq!(accepted.state, HandoffState::Accepted);
    assert_eq!(
        accepted.accepted_by.as_deref(),
        Some(AgentKind::ClaudeCode.as_str())
    );
    assert_eq!(
        accepted.accepted_by_session.as_deref(),
        Some(&valid.as_bytes()[..])
    );
    assert!(accepted.accepted_at.is_some(), "the claim is timestamped");
    assert_eq!(
        accepted.accepted_by_user, None,
        "the claim named no operator"
    );

    // Nobody claims it twice: neither the same receiver retrying nor another
    // matching session (the latter reaches the `state = 'open'` guards rather
    // than the per-receiver early return).
    let second_match = open_session(&store, ws, proj, AgentKind::ClaudeCode).await;
    for (label, receiver) in [
        ("the same receiver retrying", valid),
        ("a second matching session", second_match),
    ] {
        assert!(
            !store.writer.accept_handoff(claim(receiver)).await.unwrap(),
            "{label} must not claim an accepted handoff"
        );
        assert_eq!(
            claim_columns(&store, id).await,
            accepted,
            "{label} must leave the first claim intact"
        );
    }
}

/// Grok reuses its session id after a restart, so a receiver the
/// abandoned-session sweep just closed is still a live handoff candidate —
/// the reopen is what un-parks the claim it parked. Every *refused* accept
/// (sibling project, rival workspace, wrong agent kind) must leave the
/// baton open and the receiver's sweep traces intact: the marker parked,
/// `ended_at` still set. Only the accepted one clears them.
#[tokio::test]
async fn refused_foreign_receiver_keeps_its_sweep_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let sibling_proj = store
        .writer
        .get_or_create_project(ws, "sibling-app".to_string(), None)
        .await
        .unwrap();
    let rival_ws = store
        .writer
        .get_or_create_workspace("rival".to_string())
        .await
        .unwrap();
    // Same project name as the real one, in another workspace: a lookup by
    // name alone would conflate the two.
    let rival_proj = store
        .writer
        .get_or_create_project(rival_ws, "shared-app".to_string(), None)
        .await
        .unwrap();

    // Every receiver is a real session the abandoned-session sweep just
    // closed: a cutoff an hour in the future closes all four.
    let sibling_grok = open_session(&store, ws, sibling_proj, AgentKind::Grok).await;
    let rival_grok = open_session(&store, rival_ws, rival_proj, AgentKind::Grok).await;
    let own_codex = open_session(&store, ws, proj, AgentKind::Codex).await;
    let own_grok = open_session(&store, ws, proj, AgentKind::Grok).await;
    let now = jiff::Timestamp::now().as_microsecond();
    let hour = 3_600 * 1_000_000;
    assert_eq!(
        store
            .writer
            .close_abandoned_sessions(now + hour)
            .await
            .unwrap(),
        4,
        "the sweep must close every open session"
    );

    let id = store
        .writer
        .insert_handoff(sanitized(NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_agent: AgentKind::Grok,
            to_agent: None,
            from_session_id: None,
            summary: "pick this up".into(),
            next_steps: Vec::new(),
            open_questions: Vec::new(),
            files_touched: Vec::new(),
            cwd: None,
            owner_user: None,
        }))
        .await
        .unwrap();

    /// The sweep's traces on a receiver session: whether its claim still
    /// carries the sweep's marker, and whether its `ended_at` is still set.
    fn traces(conn: &rusqlite::Connection, session: SessionId) -> (bool, Option<i64>) {
        conn.query_row(
            "SELECT EXISTS( \
                     SELECT 1 FROM auto_improve_scheduler_claims \
                     WHERE session_id = ?1 AND last_error = ?2 \
                 ), \
                 (SELECT ended_at FROM sessions WHERE id = ?1) \
             FROM sessions WHERE id = ?1",
            rusqlite::params![
                session.as_bytes(),
                ai_memory_store::ABANDONED_SWEEP_CLAIM_ERROR
            ],
            |row| Ok((row.get::<_, bool>(0)?, row.get(1)?)),
        )
        .unwrap()
    }

    let handoff_state = || -> HandoffState {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.query_row(
            "SELECT state FROM handoffs WHERE id = ?1",
            rusqlite::params![id.as_bytes()],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
        .parse()
        .unwrap()
    };
    assert_eq!(handoff_state(), HandoffState::Open, "fixture starts open");

    // Every claim names the handoff's own scope and `Grok`; only the
    // receiver session varies.
    let claim = |session: SessionId| HandoffAcceptance {
        handoff_id: id,
        workspace_id: ws,
        project_id: proj,
        accepting_agent: AgentKind::Grok,
        accepting_session: Some(session),
        accepting_user: None,
        owner_filter: OwnerFilter::Any,
        receiving_cwd: None,
    };

    for (label, receiver) in [
        ("a Grok session of a sibling project", sibling_grok),
        ("a Grok session of another workspace", rival_grok),
        ("a session of a different agent kind", own_codex),
    ] {
        let err = store
            .writer
            .accept_handoff(claim(receiver))
            .await
            .expect_err(label);
        assert!(
            matches!(&err, StoreError::InvalidState(_)),
            "{label} must be refused as InvalidState, got {err:?}"
        );
        assert_eq!(
            handoff_state(),
            HandoffState::Open,
            "{label} must leave the handoff open"
        );
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        let (marker, ended_at) = traces(&conn, receiver);
        assert!(
            marker,
            "{label}: a refused accept must keep the sweep's marker"
        );
        assert!(
            ended_at.is_some(),
            "{label}: a refused accept must keep the sweep's ended_at"
        );
    }

    // Legitimate control: the Grok session in the handoff's own scope is
    // accepted — the generation the sweep closed is over, so the reopen
    // clears the marker and `ended_at`.
    assert!(
        store.writer.accept_handoff(claim(own_grok)).await.unwrap(),
        "a Grok restart in the handoff's own scope claims the handoff"
    );
    assert_eq!(handoff_state(), HandoffState::Accepted);
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    let (marker, ended_at) = traces(&conn, own_grok);
    assert!(!marker, "the accepted reopen must clear the sweep's marker");
    assert!(
        ended_at.is_none(),
        "the accepted reopen must clear the sweep's ended_at"
    );
}

/// Ownership still applies to batons even though pages are shared: the two
/// halves of the model must not collapse into each other.
#[tokio::test]
async fn an_owned_handoff_stays_with_its_owner_while_pages_stay_shared() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let id = store
        .writer
        .insert_handoff(sanitized(NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_agent: AgentKind::ClaudeCode,
            to_agent: None,
            from_session_id: None,
            summary: "alice's baton".into(),
            next_steps: Vec::new(),
            open_questions: Vec::new(),
            files_touched: Vec::new(),
            cwd: None,
            owner_user: owner_stamp(Some(&IdentityKey::User("alice".into())), true),
        }))
        .await
        .unwrap();

    let carol = OwnerFilter::for_actor_context(&ActorContext {
        user: Some("carol".into()),
        ..ActorContext::default()
    });

    let stolen = store
        .writer
        .accept_handoff(HandoffAcceptance {
            handoff_id: id,
            workspace_id: ws,
            project_id: proj,
            accepting_agent: AgentKind::Codex,
            accepting_session: Some(open_session(&store, ws, proj, AgentKind::Codex).await),
            accepting_user: Some(operator("carol")),
            owner_filter: carol,
            receiving_cwd: None,
        })
        .await
        .unwrap();

    assert!(
        !stolen,
        "carol must not be able to accept a baton owned by {}",
        operator("alice")
    );
}

/// Grok reuses one session id across a SessionEnd→restart, so
/// `accept_handoff` must reopen an already-ended receiver session instead of
/// rejecting it (#840) — but only *after* the exactly-once claim guard, so the
/// resurrection can never become a way to steal an already-taken baton.
#[tokio::test]
async fn accept_reopens_an_ended_receiver_session_but_keeps_claim_once() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let id = store
        .writer
        .insert_handoff(sanitized(NewHandoff {
            workspace_id: ws,
            project_id: proj,
            from_agent: AgentKind::Grok,
            to_agent: None,
            from_session_id: None,
            summary: "resume after restart".into(),
            next_steps: Vec::new(),
            open_questions: Vec::new(),
            files_touched: Vec::new(),
            cwd: None,
            owner_user: None,
        }))
        .await
        .unwrap();

    let accept = |session: SessionId| HandoffAcceptance {
        handoff_id: id,
        workspace_id: ws,
        project_id: proj,
        accepting_agent: AgentKind::Grok,
        accepting_session: Some(session),
        accepting_user: None,
        owner_filter: OwnerFilter::Any,
        receiving_cwd: None,
    };

    // The same Grok session id: opened, then ended (SessionEnd), then reused
    // when the conversation restarts and calls its first tool.
    let grok = open_session(&store, ws, proj, AgentKind::Grok).await;
    store.writer.end_session(grok, None).await.unwrap();

    let claimed = store.writer.accept_handoff(accept(grok)).await.unwrap();
    assert!(
        claimed,
        "an ended session that reuses its id must be able to accept the handoff"
    );

    // The receiver row was reopened (ended_at cleared), not left a corpse.
    let grok_bytes = grok.as_bytes().to_vec();
    let ended_at: Option<i64> = store
        .reader
        .with_conn(move |conn| {
            Ok(conn.query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                rusqlite::params![grok_bytes],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(
        ended_at.is_none(),
        "accepting a handoff must reopen the ended receiver session"
    );

    // Claim-once still holds: a *different* session cannot steal the baton the
    // reopened session already took, even though the loser is wide open.
    let loser = open_session(&store, ws, proj, AgentKind::Codex).await;
    let stolen = store
        .writer
        .accept_handoff(HandoffAcceptance {
            handoff_id: id,
            workspace_id: ws,
            project_id: proj,
            accepting_agent: AgentKind::Codex,
            accepting_session: Some(loser),
            accepting_user: None,
            owner_filter: OwnerFilter::Any,
            receiving_cwd: None,
        })
        .await
        .unwrap();
    assert!(
        !stolen,
        "the resurrection path must not let a second session steal an accepted baton"
    );
}

/// Kimi Code reuses its native session id when a session is resumed after
/// SessionEnd (observed in production 2026-10: one kimi session row carried a
/// SessionEnd and then fresh session-start/user-prompt observations under the
/// same id), so it needs the same reopen exemption as Grok — without weakening
/// any guard around it: other agents stay final-after-end, a receiver in a
/// different project is still refused, and claim-once still binds the resumed
/// session.
#[tokio::test]
async fn accept_reopens_an_ended_kimi_receiver_but_keeps_every_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let new_handoff = |summary: &str| NewHandoff {
        workspace_id: ws,
        project_id: proj,
        from_agent: AgentKind::ClaudeCode,
        to_agent: None,
        from_session_id: None,
        summary: summary.into(),
        next_steps: Vec::new(),
        open_questions: Vec::new(),
        files_touched: Vec::new(),
        cwd: None,
        owner_user: None,
    };
    let accept = |id, agent: AgentKind, session: SessionId, ws, proj| HandoffAcceptance {
        handoff_id: id,
        workspace_id: ws,
        project_id: proj,
        accepting_agent: agent,
        accepting_session: Some(session),
        accepting_user: None,
        owner_filter: OwnerFilter::Any,
        receiving_cwd: None,
    };

    // Adversarial control: an ended Claude Code session is still final — the
    // reuse exemption must not leak to agents that never reuse ids.
    let claude = open_session(&store, ws, proj, AgentKind::ClaudeCode).await;
    store.writer.end_session(claude, None).await.unwrap();
    let claude_baton = store
        .writer
        .insert_handoff(sanitized(new_handoff("claude control")))
        .await
        .unwrap();
    let err = store
        .writer
        .accept_handoff(accept(
            claude_baton,
            AgentKind::ClaudeCode,
            claude,
            ws,
            proj,
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidState(_)),
        "an ended claude-code session must still be refused: {err}"
    );

    // The resumed kimi-code session: ended at SessionEnd, then the same
    // native id comes back on resume and must be able to take the baton.
    let kimi = open_session(&store, ws, proj, AgentKind::KimiCode).await;
    store.writer.end_session(kimi, None).await.unwrap();

    let id = store
        .writer
        .insert_handoff(sanitized(new_handoff("resume after restart")))
        .await
        .unwrap();
    let claimed = store
        .writer
        .accept_handoff(accept(id, AgentKind::KimiCode, kimi, ws, proj))
        .await
        .unwrap();
    assert!(
        claimed,
        "a resumed kimi-code session must be able to accept the handoff"
    );

    // The receiver row was reopened (ended_at cleared), not left a corpse.
    let kimi_bytes = kimi.as_bytes().to_vec();
    let ended_at: Option<i64> = store
        .reader
        .with_conn(move |conn| {
            Ok(conn.query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                rusqlite::params![kimi_bytes],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(
        ended_at.is_none(),
        "accepting a handoff must reopen the ended kimi-code receiver session"
    );

    // Claim-once still binds kimi: the same resumed session must not take a
    // second baton.
    let second = store
        .writer
        .insert_handoff(sanitized(new_handoff("a second baton")))
        .await
        .unwrap();
    let claimed_again = store
        .writer
        .accept_handoff(accept(second, AgentKind::KimiCode, kimi, ws, proj))
        .await
        .unwrap();
    assert!(
        !claimed_again,
        "a kimi-code session that already claimed a handoff must not claim another"
    );

    // Adversarial control: a kimi-code session living in a DIFFERENT project
    // must not claim this project's baton (scope isolation).
    let other_proj = store
        .writer
        .get_or_create_project(ws, "other-app".to_string(), None)
        .await
        .unwrap();
    let foreign = open_session(&store, ws, other_proj, AgentKind::KimiCode).await;
    let third = store
        .writer
        .insert_handoff(sanitized(new_handoff("foreign attempt")))
        .await
        .unwrap();
    let err = store
        .writer
        .accept_handoff(accept(third, AgentKind::KimiCode, foreign, ws, proj))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidState(_)),
        "a kimi-code session from another project must be refused: {err}"
    );
}

/// Parallel live sessions in one directory each own a turn-checkpoint baton.
/// One session's checkpoint, and a receiver claiming it, must leave the other
/// live session's baton open: before this held, every completed turn retired
/// the other sessions' batons and the survivor went to whoever started next.
#[tokio::test]
async fn parallel_live_sessions_keep_their_own_checkpoint_batons() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let baton = |session: SessionId, summary: &str| NewHandoff {
        workspace_id: ws,
        project_id: proj,
        from_session_id: Some(session),
        from_agent: AgentKind::OpenCode,
        to_agent: None,
        cwd: Some("/repo".into()),
        summary: summary.into(),
        open_questions: Vec::new(),
        next_steps: Vec::new(),
        files_touched: Vec::new(),
        owner_user: None,
    };
    let alpha = open_session(&store, ws, proj, AgentKind::OpenCode).await;
    let beta = open_session(&store, ws, proj, AgentKind::OpenCode).await;
    let alpha_baton = store
        .writer
        .checkpoint_session_handoff(sanitized(baton(alpha, "alpha")))
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let beta_baton = store
        .writer
        .checkpoint_session_handoff(sanitized(baton(beta, "beta")))
        .await
        .unwrap()
        .unwrap();
    let state = |id| {
        let reader = store.reader.clone();
        async move {
            reader
                .handoff_by_id(id)
                .await
                .unwrap()
                .unwrap()
                .lifecycle
                .state
        }
    };
    assert_eq!(state(alpha_baton).await, HandoffState::Open);

    let receiver = open_session(&store, ws, proj, AgentKind::OpenCode).await;
    let claimed = store
        .writer
        .accept_handoff(HandoffAcceptance {
            handoff_id: beta_baton,
            workspace_id: ws,
            project_id: proj,
            accepting_agent: AgentKind::OpenCode,
            accepting_session: Some(receiver),
            accepting_user: None,
            owner_filter: OwnerFilter::Any,
            receiving_cwd: Some("/repo".into()),
        })
        .await
        .unwrap();
    assert!(claimed);
    assert_eq!(
        state(alpha_baton).await,
        HandoffState::Open,
        "claiming one live session's baton must not sweep another's"
    );

    // Once alpha ends, its baton is an ordinary SessionEnd baton again and the
    // same-cwd supersession applies to it.
    store.writer.end_session(alpha, None).await.unwrap();
    let gamma = open_session(&store, ws, proj, AgentKind::OpenCode).await;
    store
        .writer
        .checkpoint_session_handoff(sanitized(baton(gamma, "gamma")))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state(alpha_baton).await, HandoffState::Expired);
}

/// Concurrent conversations in one folder (#2702). An automatic baton takes
/// its source session's lineage, and neither same-directory supersession nor
/// a claim's sweep reaches across lineages: conversation Y ending, or a Y
/// baton being claimed, leaves conversation X's baton open. Within one
/// lineage both still retire the older baton (control). A session keeps the
/// first lineage it was given.
#[tokio::test]
async fn automatic_batons_supersede_only_within_their_conversation_lineage() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let session = |lineage: Option<&str>| {
        let store = &store;
        let lineage = lineage.map(|l| ai_memory_core::SessionLineage::parse(l).unwrap());
        async move {
            let id = SessionId::new();
            store
                .writer
                .begin_session(NewSession {
                    occurred_at: None,
                    id,
                    workspace_id: ws,
                    project_id: proj,
                    agent_kind: AgentKind::ClaudeCode,
                    cwd: Some("/repo".into()),
                    actor_user: None,
                    origin: None,
                    lineage,
                })
                .await
                .unwrap();
            id
        }
    };
    let ended_baton = |id: SessionId, summary: &'static str| {
        let store = &store;
        async move {
            store.writer.end_session(id, None).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            store
                .writer
                .insert_handoff(sanitized(NewHandoff {
                    workspace_id: ws,
                    project_id: proj,
                    from_session_id: Some(id),
                    from_agent: AgentKind::ClaudeCode,
                    to_agent: None,
                    cwd: Some("/repo".into()),
                    summary: summary.into(),
                    open_questions: Vec::new(),
                    next_steps: Vec::new(),
                    files_touched: Vec::new(),
                    owner_user: None,
                }))
                .await
                .unwrap()
        }
    };
    let handoff = |id| {
        let reader = store.reader.clone();
        async move { reader.handoff_by_id(id).await.unwrap().unwrap() }
    };
    let lineage_of = |id: ai_memory_core::HandoffId| {
        let path = store.db_path().to_path_buf();
        move || -> Option<String> {
            rusqlite::Connection::open(&path)
                .unwrap()
                .query_row(
                    "SELECT lineage FROM handoffs WHERE id = ?1",
                    [id.as_bytes().to_vec()],
                    |row| row.get(0),
                )
                .unwrap()
        }
    };

    let x1 = session(Some("conv-x")).await;
    // A later, different lineage never replaces the first one.
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: x1,
            workspace_id: ws,
            project_id: proj,
            agent_kind: AgentKind::ClaudeCode,
            cwd: Some("/repo".into()),
            actor_user: None,
            origin: None,
            lineage: ai_memory_core::SessionLineage::parse("conv-z"),
        })
        .await
        .unwrap();
    let x_baton = ended_baton(x1, "x one").await;
    assert_eq!(lineage_of(x_baton)().as_deref(), Some("conv-x"));

    // Conversation Y ends in the same directory: X's baton survives.
    let y1 = session(Some("conv-y")).await;
    let y_baton = ended_baton(y1, "y one").await;
    assert_eq!(handoff(x_baton).await.lifecycle.state, HandoffState::Open);
    // A session with no lineage ends there too: X's and Y's both survive.
    let n1 = session(None).await;
    let n_baton = ended_baton(n1, "plain").await;
    assert_eq!(lineage_of(n_baton)(), None);
    assert_eq!(handoff(x_baton).await.lifecycle.state, HandoffState::Open);
    assert_eq!(handoff(y_baton).await.lifecycle.state, HandoffState::Open);

    // Claiming Y's baton sweeps nothing of X's.
    let receiver_y = session(Some("conv-y")).await;
    assert!(
        store
            .writer
            .accept_handoff(HandoffAcceptance {
                handoff_id: y_baton,
                workspace_id: ws,
                project_id: proj,
                accepting_agent: AgentKind::ClaudeCode,
                accepting_session: Some(receiver_y),
                accepting_user: None,
                owner_filter: OwnerFilter::Any,
                receiving_cwd: Some("/repo".into()),
            })
            .await
            .unwrap()
    );
    assert_eq!(handoff(x_baton).await.lifecycle.state, HandoffState::Open);
    assert_eq!(handoff(n_baton).await.lifecycle.state, HandoffState::Open);

    // Control: a newer X baton in the same directory retires the older one.
    let x2 = session(Some("conv-x")).await;
    let x2_baton = ended_baton(x2, "x two").await;
    assert_eq!(
        handoff(x_baton).await.lifecycle.state,
        HandoffState::Expired
    );
    assert_eq!(handoff(x2_baton).await.lifecycle.state, HandoffState::Open);
    assert_eq!(handoff(n_baton).await.lifecycle.state, HandoffState::Open);

    // The startup selection itself is lineage-scoped (NULL matches NULL).
    let pick = |lineage: Option<&str>| {
        let reader = store.reader.clone();
        let lineage = lineage.and_then(ai_memory_core::SessionLineage::parse);
        async move {
            reader
                .startup_handoff(
                    ws,
                    proj,
                    Some("/repo".into()),
                    OwnerFilter::Any,
                    jiff::Timestamp::now(),
                    lineage,
                )
                .await
                .unwrap()
                .map(|h| h.scope.id)
        }
    };
    assert_eq!(pick(Some("conv-x")).await, Some(x2_baton));
    assert_eq!(pick(None).await, Some(n_baton));
    assert_eq!(pick(Some("conv-q")).await, None);
}

/// Automatic delivery re-checks the source inside the claim, and the claim's
/// sweep retires batons of quiet (abandoned) open sessions while sparing one
/// still in use. The selection runs on a reader before the writer claims, so
/// a source can resume in between; and OpenCode sessions that never end would
/// otherwise leave one open baton each, surfacing older conversations one by
/// one to later sessions.
#[tokio::test]
async fn startup_claim_rechecks_the_source_and_sweeps_only_quiet_open_batons() {
    use ai_memory_core::{NewObservation, ObservationKind, Sanitized, Sanitizer};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let mut batons = Vec::new();
    // Checkpoint order, oldest first: busy, abandoned, quiet.
    for summary in ["busy", "abandoned", "quiet"] {
        let session = open_session(&store, ws, proj, AgentKind::OpenCode).await;
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    session_id: session,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "prompt".into(),
                    body: summary.into(),
                    importance: 5,

                    occurred_at: None,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
        let id = store
            .writer
            .checkpoint_session_handoff(sanitized(NewHandoff {
                workspace_id: ws,
                project_id: proj,
                from_session_id: Some(session),
                from_agent: AgentKind::OpenCode,
                to_agent: None,
                cwd: Some("/repo".into()),
                summary: summary.into(),
                open_questions: Vec::new(),
                next_steps: Vec::new(),
                files_touched: Vec::new(),
                owner_user: None,
            }))
            .await
            .unwrap()
            .unwrap();
        batons.push((session, id));
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    let [
        (_, busy),
        (abandoned_session, abandoned),
        (quiet_session, quiet),
    ] = batons[..]
    else {
        unreachable!()
    };
    // Only "busy" captured anything in the last hour.
    let hour_ago = (jiff::Timestamp::now() - jiff::SignedDuration::from_hours(1)).as_microsecond();
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    for session in [abandoned_session, quiet_session] {
        conn.execute(
            "UPDATE observations SET created_at = ?1 WHERE session_id = ?2",
            rusqlite::params![hour_ago, session.as_bytes()],
        )
        .unwrap();
    }
    drop(conn);
    let cutoff = jiff::Timestamp::now() - jiff::SignedDuration::from_mins(10);
    let claim = |handoff_id, receiver| HandoffAcceptance {
        handoff_id,
        workspace_id: ws,
        project_id: proj,
        accepting_agent: AgentKind::OpenCode,
        accepting_session: Some(receiver),
        accepting_user: None,
        owner_filter: OwnerFilter::Any,
        receiving_cwd: Some("/repo".into()),
    };
    let state = |id| {
        let reader = store.reader.clone();
        async move {
            reader
                .handoff_by_id(id)
                .await
                .unwrap()
                .unwrap()
                .lifecycle
                .state
        }
    };

    // Selected earlier, but its source is in use by the time of the claim.
    let receiver = open_session(&store, ws, proj, AgentKind::OpenCode).await;
    let raced = store
        .writer
        .accept_startup_context(Some(claim(busy, receiver)), None, None, cutoff)
        .await
        .unwrap();
    assert!(!raced.handoff_accepted, "a source in use keeps its baton");
    assert_eq!(state(busy).await, HandoffState::Open);

    let receiver = open_session(&store, ws, proj, AgentKind::OpenCode).await;
    let delivered = store
        .writer
        .accept_startup_context(Some(claim(quiet, receiver)), None, None, cutoff)
        .await
        .unwrap();
    assert!(delivered.handoff_accepted);
    assert_eq!(
        state(abandoned).await,
        HandoffState::Expired,
        "an older baton of a quiet open session is superseded"
    );
    assert_eq!(
        state(busy).await,
        HandoffState::Open,
        "a session in use keeps its baton even when it is older"
    );
}

/// Two workstreams launched at once in one checkout each get a managed run.
/// A session one run's child links marks that run only: the other run's
/// status must neither report it nor count as linked, or its launcher would
/// import the other launch's transcript.
#[tokio::test]
async fn a_session_linked_by_one_managed_run_is_not_another_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let prepare = |name: &str| PrepareWorkstreamRun {
        scope_by_id: false,
        workspace_id: ws,
        project_id: proj,
        repo_fingerprint: "repo".into(),
        worktree_fingerprint: "worktree".into(),
        cwd: "/repo".into(),
        agent: AgentKind::Codex,
        automatic_harness: false,
        available_agents: Vec::new(),
        selection: WorkstreamSelection::New(name.into()),
        lease_owner: format!("launcher-{name}"),
    };
    let alpha = store
        .writer
        .prepare_workstream_run(prepare("alpha"))
        .await
        .unwrap();
    let beta = store
        .writer
        .prepare_workstream_run(prepare("beta"))
        .await
        .unwrap();
    assert_ne!(alpha.workstream_id, beta.workstream_id);
    let status = async |run| {
        let status = store.reader.managed_run_status(run).await.unwrap().unwrap();
        (status.native_session_id, status.native_session_linked)
    };

    assert!(
        store
            .writer
            .link_managed_run_session(beta.run_id, AgentKind::Codex, "native-beta")
            .await
            .unwrap()
    );
    assert_eq!(status(alpha.run_id).await, (None, false));
    assert_eq!(
        status(beta.run_id).await,
        (Some("native-beta".into()), true)
    );

    // Control: alpha's own link marks alpha, and leaves beta as it was.
    assert!(
        store
            .writer
            .link_managed_run_session(alpha.run_id, AgentKind::Codex, "native-alpha")
            .await
            .unwrap()
    );
    assert_eq!(
        status(alpha.run_id).await,
        (Some("native-alpha".into()), true)
    );
    assert_eq!(
        status(beta.run_id).await,
        (Some("native-beta".into()), true)
    );
}

/// An Antigravity `/clear` names the conversation it closed. A nested `agy -p`
/// inherits the same run id and also starts a fresh conversation, so the run
/// moves only when it still holds the named one.
#[tokio::test]
async fn managed_antigravity_clear_moves_only_the_run_holding_the_replaced_conversation() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let other_proj = store
        .writer
        .get_or_create_project(ws, "other", None)
        .await
        .unwrap();
    let alice = operator("alice");
    let run = store
        .writer
        .prepare_workstream_run_owned(
            PrepareWorkstreamRun {
                scope_by_id: true,
                workspace_id: ws,
                project_id: proj,
                repo_fingerprint: "agy-repo".into(),
                worktree_fingerprint: "agy-tree".into(),
                cwd: "/repo".into(),
                agent: AgentKind::AntigravityCli,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: WorkstreamSelection::Current,
                lease_owner: "agy-test".into(),
            },
            Some(alice.clone()),
        )
        .await
        .unwrap();
    let input = |native: &str| LinkOrAdoptManagedRunSession {
        supplied_run_id: run.run_id,
        workspace_id: ws,
        project_id: proj,
        cwd: "/repo".into(),
        resolved_cwd: None,
        agent: AgentKind::AntigravityCli,
        native_session_id: native.into(),
        owner_user: Some(alice.clone()),
    };
    let boundary = |source: &str| {
        ManagedSessionBoundary::from_session_start(AgentKind::AntigravityCli, true, Some(source))
    };
    let relink = |input, source: &str| {
        let boundary = boundary(source);
        let writer = store.writer.clone();
        async move {
            writer
                .relink_managed_session(input, boundary)
                .await
                .unwrap()
        }
    };
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(input("first"))
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(run.run_id)
    );
    store
        .writer
        .accept_managed_run_context(run.run_id)
        .await
        .unwrap();

    let hook = |native: &str, source: &str| ManagedRunHookIdentity {
        run_id: run.run_id,
        agent: AgentKind::AntigravityCli,
        cwd: Some("/repo".into()),
        resolved_cwd: None,
        native_session_id: native.into(),
        owner_user: Some(alice.clone()),
        session_start: true,
        session_boundary: boundary(source),
    };
    for source in ["clear", "clear:", "clear:unrelated", "startup", "resume"] {
        assert!(
            matches!(
                store
                    .reader
                    .managed_run_pinned_scope(hook("nested", source))
                    .await,
                Err(StoreError::ManagedRunBoundaryRefused)
            ),
            "{source}"
        );
        assert_eq!(
            relink(input("nested"), source).await,
            ManagedRunSessionLink::Refused,
            "{source}"
        );
    }
    for case in ["project", "owner", "cwd", "agent"] {
        let mut rejected = input("second");
        match case {
            "project" => rejected.project_id = other_proj,
            "owner" => rejected.owner_user = Some(operator("bob")),
            "cwd" => rejected.cwd = "/other-checkout".into(),
            "agent" => rejected.agent = AgentKind::ClaudeCode,
            _ => unreachable!(),
        }
        assert_eq!(
            relink(rejected, "clear:first").await,
            ManagedRunSessionLink::Refused,
            "{case}"
        );
    }

    assert_eq!(
        store
            .reader
            .managed_run_pinned_scope(hook("second", "clear:first"))
            .await
            .unwrap(),
        Some((ws, proj))
    );
    assert_eq!(
        relink(input("second"), "clear:first").await,
        ManagedRunSessionLink::Exact(run.run_id)
    );
    // The run left `first`: its delayed replay and a sibling naming it are late.
    for (native, source) in [("sibling", "clear:first"), ("first", "clear:second")] {
        assert_eq!(
            relink(input(native), source).await,
            ManagedRunSessionLink::Refused,
            "{native}"
        );
    }
    let status = store
        .reader
        .managed_run_status(run.run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.native_session_id.as_deref(), Some("second"));
}

/// The clear transition rechecks authority in its writer transaction, even
/// when the caller has already passed a read-side scope check.
#[tokio::test]
async fn managed_claude_clear_rechecks_scope_owner_checkout_and_lease() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let other_ws = store
        .writer
        .get_or_create_workspace("elsewhere")
        .await
        .unwrap();
    let other_proj = store
        .writer
        .get_or_create_project(ws, "other", None)
        .await
        .unwrap();
    let alice = operator("alice");
    let run = store
        .writer
        .prepare_workstream_run_owned(
            PrepareWorkstreamRun {
                scope_by_id: true,
                workspace_id: ws,
                project_id: proj,
                repo_fingerprint: "clear-repo".into(),
                worktree_fingerprint: "clear-tree".into(),
                cwd: "/repo".into(),
                agent: AgentKind::ClaudeCode,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: WorkstreamSelection::Current,
                lease_owner: "clear-test".into(),
            },
            Some(alice.clone()),
        )
        .await
        .unwrap();
    let input = |native: &str| LinkOrAdoptManagedRunSession {
        supplied_run_id: run.run_id,
        workspace_id: ws,
        project_id: proj,
        cwd: "/repo".into(),
        resolved_cwd: None,
        agent: AgentKind::ClaudeCode,
        native_session_id: native.into(),
        owner_user: Some(alice.clone()),
    };
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(input("original"))
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(run.run_id)
    );
    store
        .writer
        .accept_managed_run_context(run.run_id)
        .await
        .unwrap();
    for case in [
        "workspace",
        "project",
        "owner",
        "shared",
        "cwd",
        "agent",
        "dirty-id",
    ] {
        let mut rejected = input(case);
        match case {
            "workspace" => rejected.workspace_id = other_ws,
            "project" => rejected.project_id = other_proj,
            "owner" => rejected.owner_user = Some(operator("bob")),
            "shared" => rejected.owner_user = None,
            "cwd" => rejected.cwd = "/other-checkout".into(),
            "agent" => rejected.agent = AgentKind::Codex,
            "dirty-id" => rejected.native_session_id = "sk-abcdefghijklmnopqrstuvwx".into(),
            _ => unreachable!(),
        }
        assert_eq!(
            store
                .writer
                .relink_managed_session(rejected, ManagedSessionBoundary::Clear)
                .await
                .unwrap(),
            ManagedRunSessionLink::Refused,
            "{case}"
        );
        assert_eq!(
            store
                .reader
                .managed_run_status(run.run_id)
                .await
                .unwrap()
                .unwrap()
                .native_session_id
                .as_deref(),
            Some("original"),
            "{case}"
        );
    }
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute(
        "UPDATE managed_runs SET lease_expires_at = 1 WHERE id = ?1",
        [run.run_id.as_bytes()],
    )
    .unwrap();
    assert_eq!(
        store
            .writer
            .relink_managed_session(input("expired"), ManagedSessionBoundary::Clear)
            .await
            .unwrap(),
        ManagedRunSessionLink::Refused
    );
    store
        .writer
        .heartbeat_managed_run(run.run_id)
        .await
        .unwrap();
    assert_eq!(
        store
            .writer
            .relink_managed_session(input("cleared"), ManagedSessionBoundary::Clear)
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(run.run_id)
    );
    let history: Vec<(String, bool)> = conn.prepare("SELECT native_session_id, is_current FROM workstream_native_sessions WHERE workstream_id = ?1 ORDER BY native_session_id").unwrap()
        .query_map([run.workstream_id.as_bytes()], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_,_>>().unwrap();
    assert_eq!(
        history,
        vec![("cleared".into(), true), ("original".into(), false)]
    );
    assert_eq!(
        store
            .writer
            .relink_managed_session(input("original"), ManagedSessionBoundary::Clear)
            .await
            .unwrap(),
        ManagedRunSessionLink::Refused
    );
    store.writer.cancel_managed_run(run.run_id).await.unwrap();
    assert_eq!(
        store
            .writer
            .relink_managed_session(input("terminal"), ManagedSessionBoundary::Clear)
            .await
            .unwrap(),
        ManagedRunSessionLink::Refused
    );
}

/// An in-session `/resume` after `/clear` returns the run to a conversation
/// its workstream already held (#1944 follow-up): SessionStart `resume` may
/// relink to such an id, and capture continues. It never reaches further: a
/// never-held id, another operator, another checkout, a lapsed lease, an id
/// only another workstream held, and an id a parallel live run currently
/// holds are all refused, and a `clear` still never rewinds to a known id.
#[tokio::test]
async fn managed_claude_resume_relinks_only_to_a_session_its_workstream_held() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let alice = operator("alice");
    let prepare = |tree: &str, lease: &str, owner: String| {
        let store = &store;
        let tree = tree.to_owned();
        let lease = lease.to_owned();
        async move {
            store
                .writer
                .prepare_workstream_run_owned(
                    PrepareWorkstreamRun {
                        scope_by_id: true,
                        workspace_id: ws,
                        project_id: proj,
                        repo_fingerprint: "resume-repo".into(),
                        worktree_fingerprint: tree,
                        cwd: "/repo".into(),
                        agent: AgentKind::ClaudeCode,
                        automatic_harness: false,
                        available_agents: Vec::new(),
                        selection: WorkstreamSelection::Current,
                        lease_owner: lease,
                    },
                    Some(owner),
                )
                .await
                .unwrap()
        }
    };
    let run = prepare("resume-tree", "resume-a", alice.clone()).await;
    let input = |run_id, native: &str, owner: &str| LinkOrAdoptManagedRunSession {
        supplied_run_id: run_id,
        workspace_id: ws,
        project_id: proj,
        cwd: "/repo".into(),
        resolved_cwd: None,
        agent: AgentKind::ClaudeCode,
        native_session_id: native.into(),
        owner_user: Some(owner.to_owned()),
    };
    let link = |i: LinkOrAdoptManagedRunSession, boundary| {
        let store = &store;
        async move {
            store
                .writer
                .relink_managed_session(i, boundary)
                .await
                .unwrap()
        }
    };
    let current = |run_id| {
        let store = &store;
        async move {
            store
                .reader
                .managed_run_status(run_id)
                .await
                .unwrap()
                .unwrap()
                .native_session_id
        }
    };
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(input(run.run_id, "original", &alice))
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(run.run_id)
    );
    store
        .writer
        .accept_managed_run_context(run.run_id)
        .await
        .unwrap();
    assert_eq!(
        link(
            input(run.run_id, "cleared", &alice),
            ManagedSessionBoundary::Clear
        )
        .await,
        ManagedRunSessionLink::Exact(run.run_id)
    );

    // Adversarial: none of these may move the run off `cleared`.
    for (case, i) in [
        ("never-held", input(run.run_id, "never-held", &alice)),
        (
            "other-operator",
            input(run.run_id, "original", &operator("bob")),
        ),
        ("other-checkout", {
            let mut i = input(run.run_id, "original", &alice);
            i.cwd = "/other-checkout".into();
            i
        }),
    ] {
        assert_eq!(
            link(i, ManagedSessionBoundary::Resume).await,
            ManagedRunSessionLink::Refused,
            "{case}"
        );
        assert_eq!(
            current(run.run_id).await.as_deref(),
            Some("cleared"),
            "{case}"
        );
    }
    assert_eq!(
        link(
            input(run.run_id, "original", &alice),
            ManagedSessionBoundary::Clear
        )
        .await,
        ManagedRunSessionLink::Refused,
        "a clear (or its delayed replay) never rewinds to a known id"
    );
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute(
        "UPDATE managed_runs SET lease_expires_at = 1 WHERE id = ?1",
        [run.run_id.as_bytes()],
    )
    .unwrap();
    assert_eq!(
        link(
            input(run.run_id, "original", &alice),
            ManagedSessionBoundary::Resume
        )
        .await,
        ManagedRunSessionLink::Refused,
        "lapsed lease"
    );
    store
        .writer
        .heartbeat_managed_run(run.run_id)
        .await
        .unwrap();

    // Control: the run's own operator resumes the pre-clear conversation.
    assert_eq!(
        link(
            input(run.run_id, "original", &alice),
            ManagedSessionBoundary::Resume
        )
        .await,
        ManagedRunSessionLink::Exact(run.run_id)
    );
    assert_eq!(current(run.run_id).await.as_deref(), Some("original"));

    // A run in another workstream cannot resume into this one's history.
    let other = prepare("other-tree", "resume-b", alice.clone()).await;
    assert_ne!(other.workstream_id, run.workstream_id);
    store
        .writer
        .link_or_adopt_managed_run_session(input(other.run_id, "other-native", &alice))
        .await
        .unwrap();
    store
        .writer
        .accept_managed_run_context(other.run_id)
        .await
        .unwrap();
    assert_eq!(
        link(
            input(other.run_id, "cleared", &alice),
            ManagedSessionBoundary::Resume
        )
        .await,
        ManagedRunSessionLink::Refused,
        "an id only another workstream held"
    );
    assert_eq!(current(other.run_id).await.as_deref(), Some("other-native"));

    // A parallel live run that holds one of this workstream's earlier ids
    // keeps it: a resume never takes a session another live run captures.
    let parallel = prepare("parallel-tree", "resume-c", alice.clone()).await;
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(input(parallel.run_id, "cleared", &alice))
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(parallel.run_id)
    );
    assert_eq!(
        link(
            input(run.run_id, "cleared", &alice),
            ManagedSessionBoundary::Resume
        )
        .await,
        ManagedRunSessionLink::Refused,
        "an id a parallel live run holds"
    );
    assert_eq!(current(run.run_id).await.as_deref(), Some("original"));
    store
        .writer
        .cancel_managed_run(parallel.run_id)
        .await
        .unwrap();
    assert_eq!(
        link(
            input(run.run_id, "cleared", &alice),
            ManagedSessionBoundary::Resume
        )
        .await,
        ManagedRunSessionLink::Exact(run.run_id),
        "once the parallel run ends, the held id resumes again"
    );
}

/// An ID-selected Codex run pre-linked to `N` may relink on `SessionStart`
/// (`Clear` for `startup`/`clear` to a fresh thread `F`, `Resume` for `resume`
/// to an existing thread `S` in the same scope/operator not held by another
/// active run), while enforcing every boundary check: foreign workspace/project,
/// foreign operator, shared ownership, wrong cwd, wrong agent, dirty id, lapsed
/// lease, terminal run, non-SessionStart (`Other`), another active run's
/// session, a foreign workstream's session, and a foreign captured session.
#[tokio::test]
async fn managed_codex_relink_rechecks_scope_owner_checkout_lease_and_parallel_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let other_ws = store
        .writer
        .get_or_create_workspace("elsewhere")
        .await
        .unwrap();
    let other_proj = store
        .writer
        .get_or_create_project(ws, "other", None)
        .await
        .unwrap();
    let alice = operator("alice");
    let bob = operator("bob");
    let prepare = |workspace_id, project_id, tree: &str, lease: &str, owner: String| {
        let store = &store;
        let tree = tree.to_owned();
        let lease = lease.to_owned();
        async move {
            store
                .writer
                .prepare_workstream_run_owned(
                    PrepareWorkstreamRun {
                        scope_by_id: true,
                        workspace_id,
                        project_id,
                        repo_fingerprint: "codex-relink-repo".into(),
                        worktree_fingerprint: tree,
                        cwd: "/repo".into(),
                        agent: AgentKind::Codex,
                        automatic_harness: false,
                        available_agents: Vec::new(),
                        selection: WorkstreamSelection::Current,
                        lease_owner: lease,
                    },
                    Some(owner),
                )
                .await
                .unwrap()
        }
    };
    let run = prepare(ws, proj, "tree-a", "codex-a", alice.clone()).await;
    let input = |run_id, native: &str| LinkOrAdoptManagedRunSession {
        supplied_run_id: run_id,
        workspace_id: ws,
        project_id: proj,
        cwd: "/repo".into(),
        resolved_cwd: None,
        agent: AgentKind::Codex,
        native_session_id: native.into(),
        owner_user: Some(alice.clone()),
    };
    let current = |run_id| {
        let store = &store;
        async move {
            store
                .reader
                .managed_run_status(run_id)
                .await
                .unwrap()
                .unwrap()
                .native_session_id
        }
    };

    // Pre-link to prior thread `N`.
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(input(run.run_id, "thread-n"))
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(run.run_id)
    );
    store
        .writer
        .accept_managed_run_context(run.run_id)
        .await
        .unwrap();

    // Non-SessionStart (`Other`) cannot switch away from `thread-n`.
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(input(run.run_id, "thread-other"))
            .await
            .unwrap(),
        ManagedRunSessionLink::Refused
    );

    // Every boundary mismatch is refused for both Clear and Resume.
    for boundary in [
        ManagedSessionBoundary::Clear,
        ManagedSessionBoundary::Resume,
    ] {
        for case in [
            "workspace",
            "project",
            "owner",
            "shared",
            "cwd",
            "agent",
            "dirty-id",
        ] {
            let mut rejected = input(run.run_id, case);
            match case {
                "workspace" => rejected.workspace_id = other_ws,
                "project" => rejected.project_id = other_proj,
                "owner" => rejected.owner_user = Some(bob.clone()),
                "shared" => rejected.owner_user = None,
                "cwd" => rejected.cwd = "/other-checkout".into(),
                "agent" => rejected.agent = AgentKind::ClaudeCode,
                "dirty-id" => rejected.native_session_id = "sk-abcdefghijklmnopqrstuvwx".into(),
                _ => unreachable!(),
            }
            assert_eq!(
                store
                    .writer
                    .relink_managed_session(rejected, boundary)
                    .await
                    .unwrap(),
                ManagedRunSessionLink::Refused,
                "{boundary:?}/{case}"
            );
            assert_eq!(current(run.run_id).await.as_deref(), Some("thread-n"));
        }
    }

    // Lapsed lease is refused; renewing restores relinking.
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute(
        "UPDATE managed_runs SET lease_expires_at = 1 WHERE id = ?1",
        [run.run_id.as_bytes()],
    )
    .unwrap();
    assert_eq!(
        store
            .writer
            .relink_managed_session(input(run.run_id, "thread-f"), ManagedSessionBoundary::Clear)
            .await
            .unwrap(),
        ManagedRunSessionLink::Refused
    );
    store
        .writer
        .heartbeat_managed_run(run.run_id)
        .await
        .unwrap();

    // `Clear` (Codex `startup`/`clear`) relinks to fresh thread `F`, and refuses
    // rewinding to already-bound `thread-n`.
    assert_eq!(
        store
            .writer
            .relink_managed_session(input(run.run_id, "thread-f"), ManagedSessionBoundary::Clear)
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(run.run_id)
    );
    assert_eq!(current(run.run_id).await.as_deref(), Some("thread-f"));
    assert_eq!(
        store
            .writer
            .relink_managed_session(input(run.run_id, "thread-n"), ManagedSessionBoundary::Clear)
            .await
            .unwrap(),
        ManagedRunSessionLink::Refused
    );

    // `Resume` relinks to an existing same-scope thread `S` even if this
    // workstream did not hold it before.
    assert_eq!(
        store
            .writer
            .relink_managed_session(
                input(run.run_id, "thread-s"),
                ManagedSessionBoundary::Resume
            )
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(run.run_id)
    );
    assert_eq!(current(run.run_id).await.as_deref(), Some("thread-s"));

    // `Resume` refuses a session currently held by another active run.
    let parallel = prepare(ws, proj, "tree-b", "codex-b", alice.clone()).await;
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(input(parallel.run_id, "thread-live"))
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(parallel.run_id)
    );
    assert_eq!(
        store
            .writer
            .relink_managed_session(
                input(run.run_id, "thread-live"),
                ManagedSessionBoundary::Resume
            )
            .await
            .unwrap(),
        ManagedRunSessionLink::Refused
    );

    // `Resume` refuses a session bound to a foreign project's workstream.
    let foreign_run = prepare(ws, other_proj, "tree-foreign", "codex-f", alice.clone()).await;
    let mut foreign_link = input(foreign_run.run_id, "thread-foreign-proj");
    foreign_link.project_id = other_proj;
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(foreign_link)
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(foreign_run.run_id)
    );
    store
        .writer
        .cancel_managed_run(foreign_run.run_id)
        .await
        .unwrap();
    assert_eq!(
        store
            .writer
            .relink_managed_session(
                input(run.run_id, "thread-foreign-proj"),
                ManagedSessionBoundary::Resume
            )
            .await
            .unwrap(),
        ManagedRunSessionLink::Refused
    );

    // `Resume` refuses a session previously held by another operator's run.
    let bob_run = prepare(ws, proj, "tree-bob", "codex-bob", bob.clone()).await;
    let mut bob_link = input(bob_run.run_id, "thread-bob");
    bob_link.owner_user = Some(bob.clone());
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(bob_link)
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(bob_run.run_id)
    );
    store
        .writer
        .cancel_managed_run(bob_run.run_id)
        .await
        .unwrap();
    assert_eq!(
        store
            .writer
            .relink_managed_session(
                input(run.run_id, "thread-bob"),
                ManagedSessionBoundary::Resume
            )
            .await
            .unwrap(),
        ManagedRunSessionLink::Refused
    );

    // Terminal run refuses relink.
    store.writer.cancel_managed_run(run.run_id).await.unwrap();
    assert_eq!(
        store
            .writer
            .relink_managed_session(
                input(run.run_id, "thread-after-cancel"),
                ManagedSessionBoundary::Clear
            )
            .await
            .unwrap(),
        ManagedRunSessionLink::Refused
    );
}

#[tokio::test]
async fn prepare_workstream_run_fresh_leaves_native_session_unset() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let base = |lease: &str| PrepareWorkstreamRun {
        scope_by_id: true,
        workspace_id: ws,
        project_id: proj,
        repo_fingerprint: "fresh-repo".into(),
        worktree_fingerprint: "fresh-tree".into(),
        cwd: "/repo".into(),
        agent: AgentKind::Codex,
        automatic_harness: false,
        available_agents: Vec::new(),
        selection: WorkstreamSelection::Current,
        lease_owner: lease.into(),
    };
    let first = store
        .writer
        .prepare_workstream_run(base("first"))
        .await
        .unwrap();
    assert!(
        store
            .writer
            .link_managed_run_session(first.run_id, AgentKind::Codex, "prior-thread")
            .await
            .unwrap()
    );
    store.writer.cancel_managed_run(first.run_id).await.unwrap();

    // Control: normal prepare copies `prior-thread`.
    let resumed = store
        .writer
        .prepare_workstream_run_owned_with_options(base("resumed"), None, false, false)
        .await
        .unwrap();
    assert_eq!(resumed.native_session_id.as_deref(), Some("prior-thread"));
    assert_eq!(
        store
            .reader
            .managed_run_status(resumed.run_id)
            .await
            .unwrap()
            .unwrap()
            .native_session_id
            .as_deref(),
        Some("prior-thread")
    );
    store
        .writer
        .cancel_managed_run(resumed.run_id)
        .await
        .unwrap();

    // `--fresh` leaves `managed_runs.native_session_id` as NULL and `sync_after = 0`.
    let fresh = store
        .writer
        .prepare_workstream_run_owned_with_options(base("fresh"), None, false, true)
        .await
        .unwrap();
    assert_eq!(fresh.native_session_id, None);
    assert_eq!(fresh.sync_after, 0);
    assert_eq!(
        store
            .reader
            .managed_run_status(fresh.run_id)
            .await
            .unwrap()
            .unwrap()
            .native_session_id,
        None
    );
}

/// Stale-run recovery is a scoped, owned, single-candidate operation. The
/// controls prove that the same candidate is usable once every boundary
/// matches, while foreign owners/projects and a second linker cannot take it.
#[tokio::test]
async fn stale_codex_run_recovery_cannot_cross_project_owner_or_session_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let other_proj = store
        .writer
        .get_or_create_project(ws, "other-app", None)
        .await
        .unwrap();
    let alice = operator("alice");
    let bob = operator("bob");
    let prepare = |project_id, name: &str| PrepareWorkstreamRun {
        scope_by_id: false,
        workspace_id: ws,
        project_id,
        repo_fingerprint: format!("repo-{project_id}"),
        worktree_fingerprint: format!("worktree-{project_id}"),
        cwd: format!("/repo/{project_id}"),
        agent: AgentKind::Codex,
        automatic_harness: false,
        available_agents: Vec::new(),
        selection: WorkstreamSelection::New(name.into()),
        lease_owner: format!("launcher-{name}"),
    };

    let stale = store
        .writer
        .prepare_workstream_run_owned(prepare(proj, "stale"), Some(alice.clone()))
        .await
        .unwrap();
    assert!(store.writer.cancel_managed_run(stale.run_id).await.unwrap());
    let current = store
        .writer
        .prepare_workstream_run_owned(prepare(proj, "current"), Some(alice.clone()))
        .await
        .unwrap();
    let foreign = store
        .writer
        .prepare_workstream_run_owned(prepare(other_proj, "foreign"), Some(alice.clone()))
        .await
        .unwrap();

    let recover = |project_id, owner: Option<String>, native: &'static str| {
        store
            .writer
            .link_or_adopt_managed_run_session(LinkOrAdoptManagedRunSession {
                supplied_run_id: stale.run_id,
                workspace_id: ws,
                project_id,
                cwd: format!("/repo/{project_id}"),
                resolved_cwd: None,
                agent: AgentKind::Codex,
                native_session_id: native.into(),
                owner_user: owner,
            })
    };
    assert_eq!(
        recover(proj, Some(bob), "native-bob").await.unwrap(),
        ManagedRunSessionLink::NoMatch,
        "a second operator must not see Alice's candidate"
    );
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(LinkOrAdoptManagedRunSession {
                supplied_run_id: stale.run_id,
                workspace_id: ws,
                project_id: proj,
                cwd: "/link/a-different-worktree".into(),
                resolved_cwd: Some("/repo/a-different-worktree".into()),
                agent: AgentKind::Codex,
                native_session_id: "native-other-worktree".into(),
                owner_user: Some(alice.clone()),
            })
            .await
            .unwrap(),
        ManagedRunSessionLink::NoMatch,
        "a run in another checkout cwd must not be adopted"
    );
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(LinkOrAdoptManagedRunSession {
                supplied_run_id: stale.run_id,
                workspace_id: ws,
                project_id: other_proj,
                cwd: "/link/checkout".into(),
                resolved_cwd: Some(format!("/repo/{other_proj}")),
                agent: AgentKind::Codex,
                native_session_id: "native-foreign".into(),
                owner_user: Some(alice.clone()),
            })
            .await
            .unwrap(),
        ManagedRunSessionLink::Adopted(foreign.run_id),
        "the same owner may recover only the candidate in the named project, \
         also when the hook reports the checkout through a symlink"
    );
    assert_eq!(
        recover(proj, Some(alice.clone()), "native-alice")
            .await
            .unwrap(),
        ManagedRunSessionLink::Adopted(current.run_id)
    );
    assert_eq!(
        recover(proj, Some(alice), "native-thief").await.unwrap(),
        ManagedRunSessionLink::NoMatch,
        "a linked run cannot be rebound by a racing SessionStart"
    );
    let current_status = store
        .reader
        .managed_run_status(current.run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        current_status.native_session_id.as_deref(),
        Some("native-alice")
    );
}

/// Forced lease recovery is deliberately narrower than project write access:
/// the same operator can recover their own abandoned launcher, while another
/// operator in the same project cannot evict it. The old run becomes terminal
/// in the same transaction that creates the replacement.
#[tokio::test]
async fn force_unlock_replaces_only_the_same_operators_active_run() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let alice = operator("alice");
    let bob = operator("bob");
    let prepare = |lease_owner: &str| PrepareWorkstreamRun {
        scope_by_id: false,
        workspace_id: ws,
        project_id: proj,
        repo_fingerprint: "repo".into(),
        worktree_fingerprint: "worktree".into(),
        cwd: "/repo".into(),
        agent: AgentKind::Codex,
        automatic_harness: false,
        available_agents: Vec::new(),
        selection: WorkstreamSelection::Current,
        lease_owner: lease_owner.into(),
    };

    let abandoned = store
        .writer
        .prepare_workstream_run_owned(prepare("alice:1"), Some(alice.clone()))
        .await
        .unwrap();
    let refused = store
        .writer
        .prepare_workstream_run_owned_with_unlock(prepare("bob:2"), Some(bob), true)
        .await
        .unwrap_err();
    assert!(matches!(refused, StoreError::WorkstreamBusy(_)));
    assert!(
        store
            .writer
            .heartbeat_managed_run(abandoned.run_id)
            .await
            .unwrap(),
        "a refused cross-owner takeover must leave the original lease active"
    );

    let replacement = store
        .writer
        .prepare_workstream_run_owned_with_unlock(prepare("alice:3"), Some(alice.clone()), true)
        .await
        .unwrap();
    assert_ne!(replacement.run_id, abandoned.run_id);
    assert!(
        !store
            .writer
            .heartbeat_managed_run(abandoned.run_id)
            .await
            .unwrap(),
        "the replaced run must be terminal"
    );
    assert!(
        store
            .writer
            .heartbeat_managed_run(replacement.run_id)
            .await
            .unwrap(),
        "the replacement is the sole live control"
    );

    let solo = store
        .writer
        .prepare_workstream_run_owned(
            PrepareWorkstreamRun {
                scope_by_id: false,
                selection: WorkstreamSelection::New("solo".into()),
                ..prepare("solo:1")
            },
            None,
        )
        .await
        .unwrap();
    let solo_replacement = store
        .writer
        .prepare_workstream_run_owned_with_unlock(
            PrepareWorkstreamRun {
                scope_by_id: false,
                selection: WorkstreamSelection::Named("solo".into()),
                ..prepare("solo:2")
            },
            None,
            true,
        )
        .await
        .unwrap();
    assert_ne!(solo_replacement.run_id, solo.run_id);
}

/// Two launches in one repository are a real possibility when the operator
/// uses separate named workstreams. Recovery must refuse to guess between
/// them, and an active foreign id must not be treated as a stale trigger.
#[tokio::test]
async fn stale_codex_run_recovery_fails_closed_on_ambiguity_and_active_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let other_proj = store
        .writer
        .get_or_create_project(ws, "other-app", None)
        .await
        .unwrap();
    let owner = operator("alice");
    let prepare = |project_id, name: &str| PrepareWorkstreamRun {
        scope_by_id: false,
        workspace_id: ws,
        project_id,
        repo_fingerprint: format!("repo-{project_id}"),
        worktree_fingerprint: format!("worktree-{project_id}"),
        cwd: format!("/repo/{project_id}"),
        agent: AgentKind::Codex,
        automatic_harness: false,
        available_agents: Vec::new(),
        selection: WorkstreamSelection::New(name.into()),
        lease_owner: format!("launcher-{name}"),
    };
    let alpha = store
        .writer
        .prepare_workstream_run_owned(prepare(proj, "alpha"), Some(owner.clone()))
        .await
        .unwrap();
    let beta = store
        .writer
        .prepare_workstream_run_owned(prepare(proj, "beta"), Some(owner.clone()))
        .await
        .unwrap();
    let foreign = store
        .writer
        .prepare_workstream_run_owned(prepare(other_proj, "foreign"), Some(owner.clone()))
        .await
        .unwrap();

    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(LinkOrAdoptManagedRunSession {
                supplied_run_id: ai_memory_core::ManagedRunId::new(),
                workspace_id: ws,
                project_id: proj,
                cwd: format!("/repo/{proj}"),
                resolved_cwd: None,
                agent: AgentKind::Codex,
                native_session_id: "native-ambiguous".into(),
                owner_user: Some(owner.clone()),
            })
            .await
            .unwrap(),
        ManagedRunSessionLink::Ambiguous
    );
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(LinkOrAdoptManagedRunSession {
                supplied_run_id: alpha.run_id,
                workspace_id: ws,
                project_id: other_proj,
                cwd: format!("/repo/{other_proj}"),
                resolved_cwd: None,
                agent: AgentKind::Codex,
                native_session_id: "native-cross-project".into(),
                owner_user: Some(owner.clone()),
            })
            .await
            .unwrap(),
        ManagedRunSessionLink::Refused,
        "an active run with a mismatched boundary must not trigger adoption"
    );
    assert_eq!(
        store
            .writer
            .link_or_adopt_managed_run_session(LinkOrAdoptManagedRunSession {
                supplied_run_id: foreign.run_id,
                workspace_id: ws,
                project_id: other_proj,
                cwd: format!("/repo/{other_proj}"),
                resolved_cwd: None,
                agent: AgentKind::Codex,
                native_session_id: "native-control".into(),
                owner_user: Some(owner),
            })
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(foreign.run_id)
    );
    for run_id in [alpha.run_id, beta.run_id] {
        assert!(
            store
                .reader
                .managed_run_status(run_id)
                .await
                .unwrap()
                .unwrap()
                .native_session_id
                .is_none()
        );
    }
}

fn finish_authority(
    level: ai_memory_core::AuthLevel,
    user: Option<ai_memory_core::UserId>,
    name: Option<&str>,
) -> ai_memory_store::ManagedRunAuthority {
    ai_memory_store::ManagedRunAuthority::from_auth(
        level,
        user.map(ai_memory_core::AuthorizedViewer),
        user,
        &ActorContext {
            user: name.map(str::to_owned),
            ..ActorContext::anonymous()
        },
        false,
    )
}

fn finish_input(run_id: ai_memory_core::ManagedRunId) -> ai_memory_store::FinishWorkstreamRun {
    ai_memory_store::FinishWorkstreamRun {
        sanitizer: ai_memory_core::Sanitizer::default(),
        run_id,
        native_session_id: Some("native-finish".into()),
        source_cursor: Some("cursor-finish".into()),
        events: vec![ai_memory_core::NewWorkstreamEvent {
            event_id: "finish-event".into(),
            agent: AgentKind::Codex,
            native_session_id: "native-finish".into(),
            source_record_id: Some("record-finish".into()),
            kind: ai_memory_core::WorkstreamEventKind::Message,
            role: Some("assistant".into()),
            content: "finish snapshot evidence".into(),
            occurred_at: None,
            metadata: serde_json::json!({"owner_user": "user:alice", "is_root": true}),
        }],
        complete: true,
        segment_path: Some("raw/fixture-finish.jsonl".into()),
        exit_code: Some(0),
    }
}

async fn finish_snapshot(store: &Store) -> Vec<Vec<String>> {
    store
        .reader
        .with_conn(|conn| {
            let mut result = Vec::new();
            for table in [
                "workspaces",
                "projects",
                "managed_runs",
                "workstreams",
                "workstream_events",
                "workstream_native_sessions",
                "workstream_events_fts_data",
                "workstream_events_fts_idx",
                "workstream_events_fts_docsize",
                "workstream_events_fts_config",
                "sessions",
            ] {
                let mut stmt = conn.prepare(&format!("SELECT * FROM {table} ORDER BY 1, 2"))?;
                let columns = stmt.column_count();
                let rows = stmt.query_map([], |row| {
                    (0..columns)
                        .map(|i| row.get_ref(i).map(|v| format!("{v:?}")))
                        .collect()
                })?;
                result.push(vec![table.to_owned()]);
                result.extend(rows.collect::<Result<Vec<Vec<String>>, _>>()?);
            }
            Ok(result)
        })
        .await
        .unwrap()
}

struct FinishFixture {
    _temp: tempfile::TempDir,
    store: Store,
    ws: WorkspaceId,
    project: ProjectId,
    alice: ai_memory_core::UserId,
    bob: ai_memory_core::UserId,
}

impl FinishFixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path()).unwrap();
        let (ws, project) = scope(&store).await;
        let mut users = Vec::new();
        for name in ["alice", "bob"] {
            let id = store
                .writer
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
                .unwrap();
            store
                .writer
                .grant_memory(id, project, ai_memory_store::GrantLevel::Write, None)
                .await
                .unwrap();
            users.push(id);
        }
        store
            .writer
            .set_access_mode(project, ai_memory_store::AccessMode::Restricted)
            .await
            .unwrap();
        Self {
            _temp: temp,
            store,
            ws,
            project,
            alice: users[0],
            bob: users[1],
        }
    }

    fn alice(&self) -> ai_memory_store::ManagedRunAuthority {
        finish_authority(
            ai_memory_core::AuthLevel::User,
            Some(self.alice),
            Some("alice"),
        )
    }

    async fn run(
        &self,
        name: &str,
        owner: Option<String>,
    ) -> ai_memory_store::PreparedWorkstreamRun {
        self.store
            .writer
            .prepare_workstream_run_owned(
                PrepareWorkstreamRun {
                    scope_by_id: false,
                    workspace_id: self.ws,
                    project_id: self.project,
                    repo_fingerprint: "repo-finish".into(),
                    worktree_fingerprint: "tree-finish".into(),
                    cwd: "/repo".into(),
                    agent: AgentKind::Codex,
                    automatic_harness: false,
                    available_agents: Vec::new(),
                    selection: WorkstreamSelection::New(name.into()),
                    lease_owner: "display-only".into(),
                },
                owner,
            )
            .await
            .unwrap()
    }

    async fn refused_unchanged(
        &self,
        run_id: ai_memory_core::ManagedRunId,
        authority: ai_memory_store::ManagedRunAuthority,
    ) {
        let before = finish_snapshot(&self.store).await;
        assert!(
            self.store
                .reader
                .authorize_managed_run(run_id, authority.clone())
                .await
                .is_err(),
            "preflight must refuse"
        );
        assert!(
            self.store
                .writer
                .finish_workstream_run(authority, finish_input(run_id))
                .await
                .is_err(),
            "writer must refuse"
        );
        assert_eq!(
            finish_snapshot(&self.store).await,
            before,
            "refusal must preserve every run/event/index/link/cursor row"
        );
    }
}

#[tokio::test]
async fn owner_finish_store_refuses_another_writer_including_finished_retry() {
    let f = FinishFixture::new().await;
    let run = f.run("owned", Some(operator("alice"))).await;
    let bob = finish_authority(ai_memory_core::AuthLevel::User, Some(f.bob), Some("bob"));
    for complete in [false, true] {
        let before = finish_snapshot(&f.store).await;
        assert!(matches!(
            f.store
                .reader
                .authorize_managed_run(run.run_id, bob.clone())
                .await,
            Err(StoreError::Forbidden(_))
        ));
        let mut input = finish_input(run.run_id);
        input.complete = complete;
        assert!(
            matches!(
                f.store
                    .writer
                    .finish_workstream_run(bob.clone(), input)
                    .await,
                Err(StoreError::Forbidden(_))
            ),
            "another writer must not finish or import a batch"
        );
        assert_eq!(finish_snapshot(&f.store).await, before);
    }
    // Root has project authority but no owner identity; it never means Any.
    f.refused_unchanged(
        run.run_id,
        finish_authority(ai_memory_core::AuthLevel::Root, None, None),
    )
    .await;
    f.store
        .reader
        .authorize_managed_run(run.run_id, f.alice())
        .await
        .unwrap();
    let result = f
        .store
        .writer
        .finish_workstream_run(f.alice(), finish_input(run.run_id))
        .await
        .unwrap();
    assert_eq!(result.imported_events, 1);
    let before = finish_snapshot(&f.store).await;
    assert!(
        matches!(
            f.store
                .writer
                .finish_workstream_run(bob, finish_input(run.run_id))
                .await,
            Err(StoreError::Forbidden(_))
        ),
        "finished retries must check the owner before the dedup return"
    );
    let retry = f
        .store
        .writer
        .finish_workstream_run(f.alice(), finish_input(run.run_id))
        .await
        .unwrap();
    assert_eq!(retry.imported_events, 0);
    assert_eq!(retry.latest_sequence, result.latest_sequence);
    assert_eq!(finish_snapshot(&f.store).await, before);
    for mutate in ["event-id", "content", "cursor", "exit-code"] {
        let mut changed = finish_input(run.run_id);
        match mutate {
            "event-id" => changed.events[0].event_id = "losing-event".into(),
            "content" => changed.events[0].content = "losing payload".into(),
            "cursor" => changed.source_cursor = Some("uncommitted-cursor".into()),
            "exit-code" => changed.exit_code = Some(9),
            _ => unreachable!(),
        }
        assert!(
            matches!(
                f.store
                    .writer
                    .recover_expired_workstream_run(f.alice(), changed)
                    .await,
                Err(StoreError::InvalidState(_))
            ),
            "finished recovery must reject changed {mutate}"
        );
        assert_eq!(finish_snapshot(&f.store).await, before);
    }
    assert_eq!(
        f.store
            .writer
            .recover_expired_workstream_run(f.alice(), finish_input(run.run_id))
            .await
            .unwrap()
            .imported_events,
        0,
        "an exact owner retry remains idempotent"
    );
    for (name, auth) in [
        (
            "root-shared",
            finish_authority(ai_memory_core::AuthLevel::Root, None, None),
        ),
        ("user-shared", f.alice()),
    ] {
        let shared = f.run(name, None).await;
        f.store
            .reader
            .authorize_managed_run(shared.run_id, auth.clone())
            .await
            .unwrap();
        assert_eq!(
            f.store
                .writer
                .finish_workstream_run(auth, finish_input(shared.run_id))
                .await
                .unwrap()
                .imported_events,
            1
        );
    }
}

#[tokio::test]
async fn owner_finish_store_rechecks_write_after_preflight() {
    let f = FinishFixture::new().await;
    let run = f.run("revoke", Some(operator("alice"))).await;
    let auth = f.alice();
    f.store
        .reader
        .authorize_managed_run(run.run_id, auth.clone())
        .await
        .unwrap();
    f.store
        .writer
        .revoke_memory(f.alice, f.project, None)
        .await
        .unwrap();
    let before = finish_snapshot(&f.store).await;
    assert!(
        matches!(
            f.store
                .writer
                .finish_workstream_run(auth.clone(), finish_input(run.run_id))
                .await,
            Err(StoreError::Forbidden(_))
        ),
        "the transaction must read the current Write grant"
    );
    assert_eq!(finish_snapshot(&f.store).await, before);
    f.store
        .writer
        .grant_memory(f.alice, f.project, ai_memory_store::GrantLevel::Read, None)
        .await
        .unwrap();
    f.refused_unchanged(run.run_id, auth.clone()).await;
    f.store
        .writer
        .grant_memory(f.alice, f.project, ai_memory_store::GrantLevel::Write, None)
        .await
        .unwrap();
    f.store
        .reader
        .authorize_managed_run(run.run_id, auth.clone())
        .await
        .unwrap();
    f.store
        .writer
        .set_user_disabled(f.alice, true)
        .await
        .unwrap();
    f.store
        .reader
        .authorize_managed_run(run.run_id, auth.clone())
        .await
        .unwrap();
    // Attribution UserId is real middleware data even if a viewer marker is absent.
    let fallback = ai_memory_store::ManagedRunAuthority::from_auth(
        ai_memory_core::AuthLevel::User,
        None,
        Some(f.alice),
        &ActorContext {
            user: Some("alice".into()),
            ..ActorContext::anonymous()
        },
        false,
    );
    assert!(
        f.store
            .reader
            .authorize_managed_run(run.run_id, fallback.clone())
            .await
            .is_ok(),
        "the real DB-user attribution id must retain its Write grant without a viewer marker"
    );
    assert_eq!(
        f.store
            .writer
            .finish_workstream_run(fallback, finish_input(run.run_id))
            .await
            .unwrap()
            .imported_events,
        1
    );
}

#[tokio::test]
async fn owner_finish_store_refuses_a_deleted_user_after_preflight() {
    let f = FinishFixture::new().await;
    let run = f.run("deleted-user", Some(operator("alice"))).await;
    let auth = f.alice();
    f.store
        .writer
        .set_access_mode(f.project, ai_memory_store::AccessMode::Open)
        .await
        .unwrap();
    f.store
        .reader
        .authorize_managed_run(run.run_id, auth.clone())
        .await
        .unwrap();
    let conn = rusqlite::Connection::open(f.store.db_path()).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    assert_eq!(
        conn.execute(
            "DELETE FROM users WHERE id = ?1",
            rusqlite::params![f.alice.as_bytes()]
        )
        .unwrap(),
        1
    );
    let before = finish_snapshot(&f.store).await;
    assert!(
        matches!(
            f.store
                .reader
                .authorize_managed_run(run.run_id, auth.clone())
                .await,
            Err(StoreError::Forbidden(_))
        ),
        "a deleted DB user must be refused even in an open project"
    );
    assert!(
        matches!(
            f.store
                .writer
                .finish_workstream_run(auth, finish_input(run.run_id))
                .await,
            Err(StoreError::Forbidden(_))
        ),
        "the writer must refuse a user deleted after preflight"
    );
    assert_eq!(finish_snapshot(&f.store).await, before);
    let shared = f.run("existing-control", None).await;
    let bob = finish_authority(ai_memory_core::AuthLevel::User, Some(f.bob), Some("bob"));
    assert_eq!(
        f.store
            .writer
            .finish_workstream_run(bob, finish_input(shared.run_id))
            .await
            .unwrap()
            .imported_events,
        1
    );
}

#[tokio::test]
async fn owner_finish_store_proxy_policy_requires_server_and_authenticated_identity() {
    let f = FinishFixture::new().await;
    let run = f.run("proxy-policy", None).await;
    let actor = ActorContext {
        issuer: Some("https://idp.example".into()),
        sub: Some("alice".into()),
        ..ActorContext::anonymous()
    };
    for (level, identity, configured, message) in [
        (
            ai_memory_core::AuthLevel::Anonymous,
            actor.clone(),
            true,
            "proxy compatibility requires authenticated User capability",
        ),
        (
            ai_memory_core::AuthLevel::User,
            ActorContext::anonymous(),
            true,
            "proxy compatibility requires a canonical authenticated identity",
        ),
        (
            ai_memory_core::AuthLevel::User,
            actor.clone(),
            false,
            "proxy compatibility requires trusted server configuration",
        ),
    ] {
        let auth = ai_memory_store::ManagedRunAuthority::from_auth(
            level, None, None, &identity, configured,
        );
        let before = finish_snapshot(&f.store).await;
        assert!(
            matches!(
                f.store
                    .reader
                    .authorize_managed_run(run.run_id, auth.clone())
                    .await,
                Err(StoreError::Forbidden(_))
            ),
            "{message}"
        );
        assert!(
            matches!(
                f.store
                    .writer
                    .finish_workstream_run(auth, finish_input(run.run_id))
                    .await,
                Err(StoreError::Forbidden(_))
            ),
            "{message}"
        );
        assert_eq!(finish_snapshot(&f.store).await, before);
    }
    let proxy = ai_memory_store::ManagedRunAuthority::from_auth(
        ai_memory_core::AuthLevel::User,
        None,
        None,
        &actor,
        true,
    );
    // The legacy project exception still requires the real paired SQL scope.
    let other_ws = f
        .store
        .writer
        .get_or_create_workspace("proxy-other")
        .await
        .unwrap();
    let conn = rusqlite::Connection::open(f.store.db_path()).unwrap();
    conn.execute(
        "UPDATE workstreams SET workspace_id = ?1 WHERE id = ?2",
        rusqlite::params![other_ws.as_bytes(), run.workstream_id.as_bytes()],
    )
    .unwrap();
    f.refused_unchanged(run.run_id, proxy.clone()).await;
    conn.execute(
        "UPDATE workstreams SET workspace_id = ?1 WHERE id = ?2",
        rusqlite::params![f.ws.as_bytes(), run.workstream_id.as_bytes()],
    )
    .unwrap();
    assert_eq!(
        f.store
            .writer
            .finish_workstream_run(proxy, finish_input(run.run_id))
            .await
            .unwrap()
            .imported_events,
        1
    );
}

#[tokio::test]
async fn owner_finish_store_raw_ids_use_the_actual_project_and_workspace() {
    let f = FinishFixture::new().await;
    for (ws_name, project_name) in [
        ("acme", "foreign-project"),
        ("foreign-workspace", "shared-app"),
    ] {
        let ws = f
            .store
            .writer
            .get_or_create_workspace(ws_name)
            .await
            .unwrap();
        let project = f
            .store
            .writer
            .get_or_create_project(ws, project_name, None)
            .await
            .unwrap();
        f.store
            .writer
            .set_access_mode(project, ai_memory_store::AccessMode::Restricted)
            .await
            .unwrap();
        let run = f
            .store
            .writer
            .prepare_workstream_run_owned(
                PrepareWorkstreamRun {
                    scope_by_id: false,
                    workspace_id: ws,
                    project_id: project,
                    repo_fingerprint: "foreign".into(),
                    worktree_fingerprint: "foreign".into(),
                    cwd: "/repo".into(),
                    agent: AgentKind::Codex,
                    automatic_harness: false,
                    available_agents: Vec::new(),
                    selection: WorkstreamSelection::Current,
                    lease_owner: "foreign".into(),
                },
                Some(operator("alice")),
            )
            .await
            .unwrap();
        f.refused_unchanged(run.run_id, f.alice()).await;
        f.store
            .writer
            .grant_memory(f.alice, project, ai_memory_store::GrantLevel::Write, None)
            .await
            .unwrap();
        assert_eq!(
            f.store
                .writer
                .finish_workstream_run(f.alice(), finish_input(run.run_id))
                .await
                .unwrap()
                .imported_events,
            1
        );
    }
    // A well-shaped but nonexistent user id cannot inherit a creator or grant.
    let run = f.run("missing-user", None).await;
    f.refused_unchanged(
        run.run_id,
        finish_authority(
            ai_memory_core::AuthLevel::User,
            Some(ai_memory_core::UserId::new()),
            Some("alice"),
        ),
    )
    .await;
}

#[tokio::test]
async fn owner_finish_store_topology_reload_and_phase_controls() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    let (ws, project) = scope(&store).await;
    store
        .writer
        .set_access_mode(project, ai_memory_store::AccessMode::Restricted)
        .await
        .unwrap();
    let run = store
        .writer
        .prepare_workstream_run(PrepareWorkstreamRun {
            scope_by_id: false,
            workspace_id: ws,
            project_id: project,
            repo_fingerprint: "reload".into(),
            worktree_fingerprint: "reload".into(),
            cwd: "/repo".into(),
            agent: AgentKind::Codex,
            automatic_harness: false,
            available_agents: Vec::new(),
            selection: WorkstreamSelection::Current,
            lease_owner: "reload".into(),
        })
        .await
        .unwrap();
    let anonymous = finish_authority(ai_memory_core::AuthLevel::Anonymous, None, None);
    store
        .reader
        .authorize_managed_run(run.run_id, anonymous.clone())
        .await
        .unwrap();
    let owner_user = store
        .writer
        .create_human_user(
            NewUser {
                username: "new-user".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    let before = finish_snapshot(&store).await;
    assert!(
        matches!(
            store
                .reader
                .authorize_managed_run(run.run_id, anonymous.clone())
                .await,
            Err(StoreError::Forbidden(_))
        ),
        "topology must be reloaded without restarting the reader"
    );
    assert!(
        matches!(
            store
                .writer
                .finish_workstream_run(anonymous.clone(), finish_input(run.run_id))
                .await,
            Err(StoreError::Forbidden(_))
        ),
        "topology must be reloaded in the transaction"
    );
    assert_eq!(finish_snapshot(&store).await, before);
    let root = finish_authority(ai_memory_core::AuthLevel::Root, None, None);
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute_batch("ALTER TABLE users RENAME TO unavailable_users;")
        .unwrap();
    let before = finish_snapshot(&store).await;
    assert!(
        store
            .reader
            .authorize_managed_run(run.run_id, anonymous.clone())
            .await
            .is_err(),
        "unreadable topology must fail closed in preflight"
    );
    assert!(
        store
            .writer
            .finish_workstream_run(anonymous.clone(), finish_input(run.run_id))
            .await
            .is_err(),
        "unreadable topology must fail closed in the transaction"
    );
    assert_eq!(finish_snapshot(&store).await, before);
    conn.execute_batch("ALTER TABLE unavailable_users RENAME TO users;")
        .unwrap();
    conn.execute(
        "UPDATE managed_runs SET lease_expires_at = 0 WHERE id = ?1",
        [run.run_id.as_bytes()],
    )
    .unwrap();
    store
        .reader
        .authorize_managed_run(run.run_id, root.clone())
        .await
        .unwrap();
    assert_eq!(
        store
            .writer
            .finish_workstream_run(root.clone(), finish_input(run.run_id))
            .await
            .unwrap()
            .imported_events,
        1,
        "late active finish remains legitimate"
    );
    let before = finish_snapshot(&store).await;
    assert_eq!(
        store
            .writer
            .finish_workstream_run(root.clone(), finish_input(run.run_id))
            .await
            .unwrap()
            .imported_events,
        0
    );
    assert_eq!(finish_snapshot(&store).await, before);
    // Explicit recovery admits the original owner only when no newer run exists.
    store
        .writer
        .grant_memory(
            owner_user,
            project,
            ai_memory_store::GrantLevel::Write,
            None,
        )
        .await
        .unwrap();
    let recoverable = store
        .writer
        .prepare_workstream_run_owned(
            PrepareWorkstreamRun {
                scope_by_id: false,
                workspace_id: ws,
                project_id: project,
                repo_fingerprint: "recoverable".into(),
                worktree_fingerprint: "recoverable".into(),
                cwd: "/repo".into(),
                agent: AgentKind::Codex,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: WorkstreamSelection::New("recoverable".into()),
                lease_owner: "reload".into(),
            },
            Some("user:new-user".into()),
        )
        .await
        .unwrap();
    store
        .writer
        .cancel_managed_run(recoverable.run_id)
        .await
        .unwrap();
    let foreign_user = store
        .writer
        .create_human_user(
            NewUser {
                username: "foreign-recovery".into(),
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
        .grant_memory(
            foreign_user,
            project,
            ai_memory_store::GrantLevel::Write,
            None,
        )
        .await
        .unwrap();
    let foreign = finish_authority(
        ai_memory_core::AuthLevel::User,
        Some(foreign_user),
        Some("foreign-recovery"),
    );
    assert!(matches!(
        store
            .writer
            .recover_expired_workstream_run(foreign, finish_input(recoverable.run_id))
            .await,
        Err(StoreError::Forbidden(_))
    ));
    let owner = finish_authority(
        ai_memory_core::AuthLevel::User,
        Some(owner_user),
        Some("new-user"),
    );
    assert_eq!(
        store
            .writer
            .recover_expired_workstream_run(owner, finish_input(recoverable.run_id))
            .await
            .unwrap()
            .imported_events,
        1
    );

    // Cancel and replacement both store the existing expired phase.
    for replaced in [false, true] {
        let old = store
            .writer
            .prepare_workstream_run(PrepareWorkstreamRun {
                scope_by_id: false,
                workspace_id: ws,
                project_id: project,
                repo_fingerprint: "reload".into(),
                worktree_fingerprint: "reload".into(),
                cwd: "/repo".into(),
                agent: AgentKind::Codex,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: WorkstreamSelection::Current,
                lease_owner: "reload".into(),
            })
            .await
            .unwrap();
        if replaced {
            conn.execute(
                "UPDATE managed_runs SET lease_expires_at = 0 WHERE id = ?1",
                [old.run_id.as_bytes()],
            )
            .unwrap();
            let replacement = store
                .writer
                .prepare_workstream_run(PrepareWorkstreamRun {
                    scope_by_id: false,
                    workspace_id: ws,
                    project_id: project,
                    repo_fingerprint: "reload".into(),
                    worktree_fingerprint: "reload".into(),
                    cwd: "/repo".into(),
                    agent: AgentKind::Codex,
                    automatic_harness: false,
                    available_agents: Vec::new(),
                    selection: WorkstreamSelection::Current,
                    lease_owner: "replacement".into(),
                })
                .await
                .unwrap();
            conn.execute(
                "UPDATE managed_runs SET started_at = 7 WHERE id IN (?1, ?2)",
                rusqlite::params![old.run_id.as_bytes(), replacement.run_id.as_bytes()],
            )
            .unwrap();
        } else {
            store.writer.cancel_managed_run(old.run_id).await.unwrap();
        }
        let before = finish_snapshot(&store).await;
        assert!(matches!(
            store
                .writer
                .finish_workstream_run(root.clone(), finish_input(old.run_id))
                .await,
            Err(StoreError::InvalidState(_))
        ));
        if replaced {
            assert!(matches!(
                store
                    .writer
                    .recover_expired_workstream_run(root.clone(), finish_input(old.run_id))
                    .await,
                Err(StoreError::InvalidState(_))
            ));
        } else {
            assert_eq!(
                store
                    .writer
                    .recover_expired_workstream_run(root.clone(), finish_input(old.run_id))
                    .await
                    .unwrap()
                    .imported_events,
                0,
                "the unsuperseded expired run is recoverable and stable event ids remain idempotent"
            );
        }
        if replaced {
            assert_eq!(finish_snapshot(&store).await, before);
        }
    }
    let before = finish_snapshot(&store).await;
    assert!(matches!(
        store
            .reader
            .authorize_managed_run(ai_memory_core::ManagedRunId::new(), root.clone())
            .await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store
            .writer
            .finish_workstream_run(root, finish_input(ai_memory_core::ManagedRunId::new()))
            .await,
        Err(StoreError::NotFound(_))
    ));
    assert_eq!(finish_snapshot(&store).await, before);
}

#[tokio::test]
async fn owner_finish_store_strict_resolution_refuses_pairing_missing_and_sql_failure() {
    let f = FinishFixture::new().await;
    let run = f.run("broken-scope", Some(operator("alice"))).await;
    let conn = rusqlite::Connection::open(f.store.db_path()).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=OFF; PRAGMA ignore_check_constraints=ON;")
        .unwrap();
    let other_ws = f
        .store
        .writer
        .get_or_create_workspace("other")
        .await
        .unwrap();
    conn.execute(
        "UPDATE workstreams SET workspace_id = ?1 WHERE id = ?2",
        rusqlite::params![other_ws.as_bytes(), run.workstream_id.as_bytes()],
    )
    .unwrap();
    let root_owner = finish_authority(ai_memory_core::AuthLevel::Root, None, Some("alice"));
    f.refused_unchanged(run.run_id, root_owner).await;
    conn.execute(
        "UPDATE workstreams SET workspace_id = ?1 WHERE id = ?2",
        rusqlite::params![f.ws.as_bytes(), run.workstream_id.as_bytes()],
    )
    .unwrap();
    for bytes in [vec![1, 2, 3], WorkspaceId::new().as_bytes().to_vec()] {
        conn.execute(
            "UPDATE workstreams SET workspace_id = ?1 WHERE id = ?2",
            rusqlite::params![bytes, run.workstream_id.as_bytes()],
        )
        .unwrap();
        f.refused_unchanged(run.run_id, f.alice()).await;
    }
    conn.execute(
        "UPDATE workstreams SET workspace_id = ?1 WHERE id = ?2",
        rusqlite::params![f.ws.as_bytes(), run.workstream_id.as_bytes()],
    )
    .unwrap();
    conn.execute(
        "UPDATE workstreams SET project_id = ?1 WHERE id = ?2",
        rusqlite::params![ProjectId::new().as_bytes(), run.workstream_id.as_bytes()],
    )
    .unwrap();
    f.refused_unchanged(run.run_id, f.alice()).await;
    conn.execute(
        "UPDATE workstreams SET project_id = ?1 WHERE id = ?2",
        rusqlite::params![f.project.as_bytes(), run.workstream_id.as_bytes()],
    )
    .unwrap();
    conn.execute(
        "UPDATE projects SET access_mode = 'unknown' WHERE id = ?1",
        [f.project.as_bytes()],
    )
    .unwrap();
    f.refused_unchanged(run.run_id, f.alice()).await;
    conn.execute(
        "UPDATE projects SET access_mode = 'restricted' WHERE id = ?1",
        [f.project.as_bytes()],
    )
    .unwrap();
    conn.execute_batch("ALTER TABLE project_grants RENAME TO unavailable_grants;")
        .unwrap();
    f.refused_unchanged(run.run_id, f.alice()).await;
    // The common resolver also refuses when its authorization data is
    // unreadable; a store fault must not open a restricted project.
    let common = ai_memory_store::resolve_project_authz(
        &conn,
        f.ws,
        f.project,
        &ai_memory_store::ProjectPrincipal::user(f.alice),
        true,
    );
    assert!(common.is_err());
    conn.execute_batch("ALTER TABLE unavailable_grants RENAME TO project_grants;")
        .unwrap();
    conn.execute(
        "UPDATE projects SET created_by = ?1 WHERE id = ?2",
        rusqlite::params![vec![1_u8, 2, 3], f.project.as_bytes()],
    )
    .unwrap();
    f.refused_unchanged(run.run_id, f.alice()).await;
    conn.execute(
        "UPDATE projects SET created_by = NULL WHERE id = ?1",
        [f.project.as_bytes()],
    )
    .unwrap();
    conn.execute(
        "UPDATE managed_runs SET workstream_id = ?1 WHERE id = ?2",
        rusqlite::params![
            ai_memory_core::WorkstreamId::new().as_bytes(),
            run.run_id.as_bytes()
        ],
    )
    .unwrap();
    f.refused_unchanged(run.run_id, f.alice()).await;
    conn.execute(
        "UPDATE managed_runs SET workstream_id = ?1 WHERE id = ?2",
        rusqlite::params![run.workstream_id.as_bytes(), run.run_id.as_bytes()],
    )
    .unwrap();
    f.store
        .reader
        .authorize_managed_run(run.run_id, f.alice())
        .await
        .unwrap();
    assert_eq!(
        f.store
            .writer
            .finish_workstream_run(f.alice(), finish_input(run.run_id))
            .await
            .unwrap()
            .imported_events,
        1
    );
}

#[tokio::test]
async fn owner_finish_store_keeps_qualified_identity_namespaces() {
    let f = FinishFixture::new().await;
    let identity = IdentityKey::Subject {
        issuer: "https://idp.example".into(),
        subject: "alice".into(),
    };
    let run = f.run("subject-owned", Some(identity.storage_key())).await;
    // A display username matching another identity's subject is a different owner.
    f.refused_unchanged(run.run_id, f.alice()).await;
    let subject = ai_memory_store::ManagedRunAuthority::from_auth(
        ai_memory_core::AuthLevel::User,
        Some(ai_memory_core::AuthorizedViewer(f.alice)),
        Some(f.alice),
        &identity.to_actor_context(),
        false,
    );
    let other_issuer = IdentityKey::Subject {
        issuer: "https://other-idp.example".into(),
        subject: "alice".into(),
    };
    let foreign = ai_memory_store::ManagedRunAuthority::from_auth(
        ai_memory_core::AuthLevel::User,
        Some(ai_memory_core::AuthorizedViewer(f.alice)),
        Some(f.alice),
        &other_issuer.to_actor_context(),
        false,
    );
    f.refused_unchanged(run.run_id, foreign).await;
    f.store
        .reader
        .authorize_managed_run(run.run_id, subject.clone())
        .await
        .unwrap();
    assert_eq!(
        f.store
            .writer
            .finish_workstream_run(subject, finish_input(run.run_id))
            .await
            .unwrap()
            .imported_events,
        1
    );
}

#[tokio::test]
async fn native_identity_store_link_refuses_original_dirty_bytes() {
    let f = FinishFixture::new().await;
    let run = f.run("identity-link", Some(operator("alice"))).await;
    for id in [
        "native\0tail".to_owned(),
        "native\u{202e}tail".into(),
        "sk-abcdefghijklmnopqrstuvwx".into(),
        "x".repeat(513),
    ] {
        let before = finish_snapshot(&f.store).await;
        let result = f
            .store
            .writer
            .link_managed_run_session(run.run_id, AgentKind::Codex, id)
            .await;
        assert!(
            matches!(result, Err(_) | Ok(false)),
            "dirty native identity must not link"
        );
        assert_eq!(finish_snapshot(&f.store).await, before);
    }
    let exact = "界".repeat(170) + "ab";
    assert_eq!(exact.len(), 512);
    assert!(
        f.store
            .writer
            .link_managed_run_session(run.run_id, AgentKind::Codex, exact.clone())
            .await
            .unwrap()
    );
    assert_eq!(
        f.store
            .reader
            .managed_run_status(run.run_id)
            .await
            .unwrap()
            .unwrap()
            .native_session_id,
        Some(exact)
    );
}

#[tokio::test]
async fn native_identity_store_adoption_refuses_before_link() {
    let f = FinishFixture::new().await;
    let run = f.run("identity-adopt", Some(operator("alice"))).await;
    let input = |id: &str| LinkOrAdoptManagedRunSession {
        supplied_run_id: run.run_id,
        workspace_id: f.ws,
        project_id: f.project,
        cwd: "/repo".into(),
        resolved_cwd: None,
        agent: AgentKind::Codex,
        native_session_id: id.into(),
        owner_user: Some(operator("alice")),
    };
    let before = finish_snapshot(&f.store).await;
    let result = f
        .store
        .writer
        .link_or_adopt_managed_run_session(input("sk-abcdefghijklmnopqrstuvwx"))
        .await;
    assert!(
        matches!(result, Ok(ManagedRunSessionLink::Refused) | Err(_)),
        "dirty native identity must not adopt"
    );
    assert_eq!(finish_snapshot(&f.store).await, before);
    assert_eq!(
        f.store
            .writer
            .link_or_adopt_managed_run_session(input("vendor-session_01"))
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(run.run_id)
    );
}

#[tokio::test]
async fn native_identity_store_finish_refuses_without_sql_or_index_mutation() {
    let f = FinishFixture::new().await;
    let run = f.run("identity-finish", Some(operator("alice"))).await;
    for (run_id, event_id) in [
        (
            Some("sk-abcdefghijklmnopqrstuvwx"),
            "sk-abcdefghijklmnopqrstuvwx",
        ),
        (None, "native\u{200b}tail"),
    ] {
        let mut input = finish_input(run.run_id);
        input.native_session_id = run_id.map(str::to_owned);
        input.events[0].native_session_id = event_id.into();
        if run_id.is_some() {
            input.events.clear();
        }
        let before = finish_snapshot(&f.store).await;
        assert!(
            matches!(
                f.store
                    .writer
                    .finish_workstream_run(f.alice(), input.clone())
                    .await,
                Err(StoreError::InvalidState(_))
            ),
            "dirty finish identity must be refused"
        );
        assert_eq!(finish_snapshot(&f.store).await, before);
        let bob = finish_authority(ai_memory_core::AuthLevel::User, Some(f.bob), Some("bob"));
        assert!(
            matches!(
                f.store.writer.finish_workstream_run(bob, input).await,
                Err(StoreError::Forbidden(_))
            ),
            "ownership must precede identity validation"
        );
        assert_eq!(finish_snapshot(&f.store).await, before);
    }
    assert_eq!(
        f.store
            .writer
            .finish_workstream_run(f.alice(), finish_input(run.run_id))
            .await
            .unwrap()
            .imported_events,
        1
    );
}

#[tokio::test]
async fn native_identity_store_history_projects_unknown_without_rewriting() {
    let f = FinishFixture::new().await;
    let run = f.run("identity-history", Some(operator("alice"))).await;
    f.store
        .writer
        .finish_workstream_run(f.alice(), finish_input(run.run_id))
        .await
        .unwrap();
    let conn = rusqlite::Connection::open(f.store.db_path()).unwrap();
    let dirty = "sk-abcdefghijklmnopqrstuvwx";
    conn.execute(
        "UPDATE workstream_events SET native_session_id = ?1",
        [dirty],
    )
    .unwrap();
    let before = finish_snapshot(&f.store).await;
    for query in ["", "snapshot"] {
        let events = f
            .store
            .reader
            .search_workstream_events(
                run.workstream_id,
                query.to_owned(),
                10,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].native_session_id, "",
            "legacy dirty identity must project UNKNOWN"
        );
        assert_eq!(events[0].content, "finish snapshot evidence");
        assert_eq!(events[0].sequence, 1);
    }
    assert_eq!(finish_snapshot(&f.store).await, before);
    let stored: String = conn
        .query_row("SELECT native_session_id FROM workstream_events", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stored, dirty);
    conn.execute(
        "UPDATE workstream_events SET native_session_id = ?1",
        ["vendor-界-01"],
    )
    .unwrap();
    assert_eq!(
        f.store
            .reader
            .search_workstream_events(
                run.workstream_id,
                "".into(),
                10,
                ai_memory_core::Sanitizer::default(),
            )
            .await
            .unwrap()[0]
            .native_session_id,
        "vendor-界-01"
    );
}

/// The cross-project profile under invariant #16: two harnesses of one
/// operator (or that operator's two machines) resolving the private profile
/// at the same moment converge on one project, never two, and an entry either
/// writes is the other's to read. A second operator resolves elsewhere and
/// cannot open the first one's profile, while knowledge in an ordinary shared
/// project stays shared between them.
#[tokio::test]
async fn two_harnesses_of_one_operator_share_one_private_profile() {
    use ai_memory_core::profile::{EffectiveProfileShare, user_profile_project};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let new_user = |name: &str| NewUser {
        username: name.into(),
        name: None,
        email: None,
    };
    let alice = store
        .writer
        .create_human_user(new_user("alice"), UserRole::User, None, false)
        .await
        .unwrap();
    let bob = store
        .writer
        .create_human_user(new_user("bob"), UserRole::User, None, false)
        .await
        .unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();

    let resolve = || {
        ai_memory_store::create_profile_scope(
            &store.reader,
            &store.writer,
            EffectiveProfileShare::User,
            ws,
            Some(alice),
        )
    };
    let (claude, codex) = tokio::join!(resolve(), resolve());
    let (claude, codex) = (claude.unwrap(), codex.unwrap());
    assert_eq!(claude, codex, "two harnesses must not split one profile");

    store
        .writer
        .upsert_page(page(
            claude.workspace_id,
            claude.project_id,
            "profile/tools/pnpm.md",
            "Pnpm",
            "Use pnpm, not npm.",
        ))
        .await
        .unwrap();
    let seen_by_codex = ai_memory_store::lookup_profile_scope(
        &store.reader,
        EffectiveProfileShare::User,
        ws,
        Some(alice),
    )
    .await
    .unwrap()
    .expect("the other harness finds the same profile");
    let entries = store
        .reader
        .profile_entries(seen_by_codex.workspace_id, seen_by_codex.project_id)
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].statement, "Use pnpm, not npm.");

    assert_eq!(
        ai_memory_store::lookup_profile_scope(
            &store.reader,
            EffectiveProfileShare::User,
            ws,
            Some(bob),
        )
        .await
        .unwrap(),
        None,
        "bob resolves to his own profile, not alice's"
    );
    let refused = ai_memory_store::lookup_existing_scope_guarded(
        &store.reader,
        "default",
        &user_profile_project(alice),
        Some(bob),
        ai_memory_store::ProjectAccess::Read,
    )
    .await;
    assert!(refused.is_err(), "bob cannot open alice's private profile");

    // Control: the profile being private changes nothing about shared pages.
    let (shared_ws, shared_proj) = scope(&store).await;
    store
        .writer
        .upsert_page(page(
            shared_ws,
            shared_proj,
            "notes/db.md",
            "Db",
            "Postgres 17.",
        ))
        .await
        .unwrap();
    for viewer in [alice, bob] {
        let read = store
            .reader
            .authorize_project(
                shared_ws,
                shared_proj,
                ai_memory_store::ProjectPrincipal::user(viewer),
                true,
                ai_memory_store::ProjectAccess::Read,
            )
            .await
            .unwrap();
        assert!(read.is_ok(), "an open project stays shared");
    }
}

/// R1 observation stream, per-project isolation (row 1). The stream maps an
/// observation to `sessions/<id>.md` by session id, so the two lookups it
/// joins are each a place a foreign scope could leak in: an observation from
/// another project voting for this project's page, or this project's
/// observation voting for a same-path page in another project. Both must be
/// filtered to the queried `(workspace_id, project_id)`.
#[tokio::test]
async fn observation_stream_never_crosses_a_project_or_workspace() {
    use super::retrieval_observation_stream::{observe, search, session, session_page, stream_on};

    let tmp = tempfile::tempdir().unwrap();
    let mut store = Store::open(tmp.path()).unwrap();
    store.reader.set_retrieval_tuning(stream_on());
    let (ws, home) = scope(&store).await;
    let foreign = store
        .writer
        .get_or_create_project(ws, "foreign-app".to_string(), None)
        .await
        .unwrap();
    let other_ws = store
        .writer
        .get_or_create_workspace("other-ws".to_string())
        .await
        .unwrap();
    let twin = store
        .writer
        .get_or_create_project(other_ws, "shared-app".to_string(), None)
        .await
        .unwrap();

    // A home session whose evidence lives only in its observation. Pages at
    // its session path exist in the foreign project and the cross-workspace
    // twin, but not (yet) at home.
    let sid = session(&store, ws, home).await;
    // The foreign and twin scopes write before and after it, so home's
    // observation sits inside their slice of the shared log and only the
    // scope predicates can keep it out.
    let foreign_sid = session(&store, ws, foreign).await;
    let twin_sid = session(&store, other_ws, twin).await;
    observe(&store, ws, foreign, foreign_sid, "foreign chatter before").await;
    observe(&store, other_ws, twin, twin_sid, "twin chatter before").await;
    let evidence = observe(&store, ws, home, sid, "the lynx password rotation plan").await;
    observe(&store, ws, foreign, foreign_sid, "foreign chatter after").await;
    observe(&store, other_ws, twin, twin_sid, "twin chatter after").await;
    session_page(&store, ws, foreign, sid, "foreign copy").await;
    session_page(&store, other_ws, twin, sid, "twin copy").await;

    // The same bounds apply to raw hits, even when there is no session page.
    for (workspace, project, expected) in [(ws, home, 1), (ws, foreign, 0), (other_ws, twin, 0)] {
        let raw = store
            .reader
            .search_observations_for_project(workspace, project, "lynx".into(), 5)
            .await
            .unwrap();
        assert_eq!(raw.len(), expected);
        if let Some(hit) = raw.first() {
            assert_eq!(hit.id, evidence);
        }
    }

    // Home's observation must not vote for a page outside home...
    assert!(
        search(&store, ws, home, "lynx").await.is_empty(),
        "a home observation lifted a foreign page into home results"
    );
    // ...and the foreign scopes must not be lifted by home's observation.
    assert!(
        search(&store, ws, foreign, "lynx").await.is_empty(),
        "another project's observation lifted this project's page"
    );
    assert!(
        search(&store, other_ws, twin, "lynx").await.is_empty(),
        "another workspace's observation lifted this workspace's page"
    );

    // A foreign session's own observation votes for its own page there, and
    // never surfaces at home.
    session_page(&store, ws, foreign, foreign_sid, "foreign session").await;
    observe(&store, ws, foreign, foreign_sid, "ibex budget numbers").await;
    assert!(search(&store, ws, home, "ibex").await.is_empty());
    assert_eq!(search(&store, ws, foreign, "ibex").await.len(), 1);

    // Control: once home has its own session page, home's observation lifts
    // exactly that page.
    session_page(&store, ws, home, sid, "home copy").await;
    let hits = search(&store, ws, home, "lynx").await;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0.path.as_str(), format!("sessions/{sid}.md"));
    assert_eq!(hits[0].0.title, format!("sessions/{sid}.md"));
    assert_eq!(hits[0].1.observation_ids, vec![evidence]);
    let home_ids = store
        .reader
        .latest_page_ids_by_paths(ws, home, vec![format!("sessions/{sid}.md")])
        .await
        .unwrap();
    assert_eq!(vec![hits[0].0.id], home_ids, "the vote went to home's page");
}

/// R1 observation stream, pages shared (row 5a, invariant #16). Operator B's
/// session, page and observations in a shared project are evidence for
/// operator A's query: neither the session owner nor `author_id` becomes a
/// read filter on the stream.
#[tokio::test]
async fn another_operators_observations_lift_their_session_page_in_a_shared_project() {
    use super::retrieval_observation_stream::{observe, search, stream_on};

    let tmp = tempfile::tempdir().unwrap();
    let mut store = Store::open(tmp.path()).unwrap();
    store.reader.set_retrieval_tuning(stream_on());
    let (ws, proj) = scope(&store).await;
    let operator_b = store
        .writer
        .create_human_user(
            NewUser {
                username: "operator-b".into(),
                name: None,
                email: None,
            },
            UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    let sid = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: sid,
            workspace_id: ws,
            project_id: proj,
            agent_kind: AgentKind::Codex,
            cwd: Some("/repo".into()),
            actor_user: Some(operator("operator-b")),
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    store
        .writer
        .upsert_page(NewPage {
            author_id: Some(operator_b),
            ..page(
                ws,
                proj,
                &format!("sessions/{sid}.md"),
                "B's session",
                "Operator B worked on the build.",
            )
        })
        .await
        .unwrap();
    let evidence = observe(
        &store,
        ws,
        proj,
        sid,
        "the walrus migration needs a backfill",
    )
    .await;

    // Operator A's query carries no owner coordinate: hybrid search has none.
    let hits = search(&store, ws, proj, "walrus backfill").await;
    assert_eq!(hits.len(), 1, "B's session evidence must be visible to A");
    assert_eq!(hits[0].0.path.as_str(), format!("sessions/{sid}.md"));
    assert_eq!(hits[0].1.observation_ids, vec![evidence]);
}

/// Begin a session owned by `owner` (`None`: unattributed, as a single-user
/// server or a legacy row stores it).
async fn owned_session(
    store: &Store,
    ws: WorkspaceId,
    proj: ProjectId,
    owner: Option<String>,
) -> SessionId {
    let id = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id,
            workspace_id: ws,
            project_id: proj,
            agent_kind: AgentKind::Codex,
            cwd: Some("/repo".into()),
            actor_user: owner,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    id
}

async fn explained_search_as(
    store: &Store,
    ws: WorkspaceId,
    proj: ProjectId,
    query: &str,
    owner: &OwnerFilter,
) -> Vec<(ai_memory_store::PageHit, ai_memory_store::SearchExplain)> {
    store
        .reader
        .hybrid_search_scopes(
            &[(ws, proj)],
            ai_memory_store::HybridSearch {
                query,
                vector: None,
                limit: 10,
                expiry_cutoff_us: None,
                include_superseded: false,
                explain: true,
                owner,
                filter: ai_memory_store::PageFilter::default(),
            },
        )
        .await
        .unwrap()
        .0
        .into_iter()
        .map(|(hit, details)| (hit, details.unwrap()))
        .collect()
}

/// Session pages are shared (invariant #16), so another operator's
/// observations may still vote for one. The observation text is not: the
/// excerpt a vote attaches, the observation ids in `explain`, and the
/// raw-observation fallback follow the session timeline's owner rule, so
/// operator B searching A's words learns that A's session page matches but
/// never reads A's observation. Controls: A sees their own excerpt, and an
/// unattributed session's excerpt reaches everyone, as does the unfiltered
/// single-user path.
#[tokio::test]
async fn observation_excerpts_follow_the_session_owner_while_the_vote_stays_shared() {
    use super::retrieval_observation_stream::{observe, session_page};

    let tmp = tempfile::TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let alice = OwnerFilter::User(operator("alice"));
    let bob = OwnerFilter::User(operator("bob"));

    let a_session = owned_session(&store, ws, proj, Some(operator("alice"))).await;
    session_page(&store, ws, proj, a_session, "Alice worked on the build.").await;
    let a_obs = observe(
        &store,
        ws,
        proj,
        a_session,
        "alice private quasar credentials discussion",
    )
    .await;
    let shared_session = owned_session(&store, ws, proj, None).await;
    session_page(&store, ws, proj, shared_session, "A legacy session.").await;
    let shared_obs = observe(&store, ws, proj, shared_session, "the zebra migration plan").await;

    let a_path = format!("sessions/{a_session}.md");

    // B: the vote still lifts A's shared session page, but nothing of A's
    // observation comes with it.
    let hits = explained_search_as(&store, ws, proj, "quasar", &bob).await;
    let (hit, details) = hits
        .iter()
        .find(|(hit, _)| hit.path.as_str() == a_path)
        .expect("the shared session page still ranks for B");
    assert_eq!(details.observation_rank, Some(1));
    assert!(details.observation_ids.is_empty(), "{details:?}");
    assert!(!hit.snippet.contains("quasar"), "{}", hit.snippet);
    assert!(!hit.snippet.contains("credentials"), "{}", hit.snippet);
    assert!(
        hit.snippet.contains("Alice worked"),
        "page's own snippet: {}",
        hit.snippet
    );
    assert!(!hit.title.is_empty());
    for filter in [&bob, &OwnerFilter::Unattributed] {
        let raw = store
            .reader
            .search_observations_for_project_as(ws, proj, "quasar".into(), 10, filter.clone())
            .await
            .unwrap();
        assert!(
            raw.is_empty(),
            "{filter:?} must get no raw hit from A: {raw:?}"
        );
    }

    // Control: A reads their own excerpt and raw hit.
    let hits = explained_search_as(&store, ws, proj, "quasar", &alice).await;
    let (hit, details) = hits
        .iter()
        .find(|(hit, _)| hit.path.as_str() == a_path)
        .unwrap();
    assert_eq!(details.observation_ids, vec![a_obs]);
    assert!(hit.snippet.contains("quasar"), "{}", hit.snippet);
    let raw = store
        .reader
        .search_observations_for_project_as(ws, proj, "quasar".into(), 10, alice.clone())
        .await
        .unwrap();
    assert_eq!(raw.len(), 1);
    assert_eq!(raw[0].session_id, a_session);

    // Control: an unattributed session's excerpt reaches every viewer.
    let shared_path = format!("sessions/{shared_session}.md");
    for filter in [&alice, &bob, &OwnerFilter::Unattributed, &OwnerFilter::Any] {
        let hits = explained_search_as(&store, ws, proj, "zebra", filter).await;
        let (hit, details) = hits
            .iter()
            .find(|(hit, _)| hit.path.as_str() == shared_path)
            .unwrap();
        assert_eq!(details.observation_ids, vec![shared_obs], "{filter:?}");
        assert!(hit.snippet.contains("zebra"), "{filter:?}: {}", hit.snippet);
        let raw = store
            .reader
            .search_observations_for_project_as(ws, proj, "zebra".into(), 10, filter.clone())
            .await
            .unwrap();
        assert_eq!(raw.len(), 1, "{filter:?}");
    }

    // Control: the unfiltered single-user path is unchanged.
    let hits = explained_search_as(&store, ws, proj, "quasar", &OwnerFilter::Any).await;
    let (hit, _) = hits
        .iter()
        .find(|(hit, _)| hit.path.as_str() == a_path)
        .unwrap();
    assert!(hit.snippet.contains("quasar"), "{}", hit.snippet);
}

#[tokio::test]
async fn observation_refill_keeps_the_scope_and_withholds_another_owners_evidence() {
    use super::retrieval_observation_stream::{observe, session_page};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let busy = owned_session(&store, ws, proj, None).await;
    let quiet = owned_session(&store, ws, proj, Some(operator("alice"))).await;
    session_page(&store, ws, proj, busy, "Diagnostics").await;
    session_page(&store, ws, proj, quiet, "Decision").await;
    for i in 0..160 {
        observe(&store, ws, proj, busy, &format!("zircon zircon {i}")).await;
    }
    // A same-path page here cannot inherit a foreign vote, even inside
    // the project's rowid span and after exhausting its ordinary window.
    let (other_ws, other_proj) =
        super::retrieval_observation_stream::scope(&store, "other", "app").await;
    let foreign = owned_session(&store, other_ws, other_proj, None).await;
    session_page(&store, ws, proj, foreign, "Local copy").await;
    session_page(&store, other_ws, other_proj, foreign, "Foreign copy").await;
    observe(&store, other_ws, other_proj, foreign, "zircon launch plan").await;
    let id = observe(
        &store,
        ws,
        proj,
        quiet,
        "zircon was postponed until Thursday",
    )
    .await;

    for name in ["bob", "alice"] {
        let owner = OwnerFilter::User(operator(name));
        let hits = explained_search_as(&store, ws, proj, "zircon", &owner).await;
        assert_eq!(hits.len(), 2);
        let (hit, details) = &hits[1];
        assert_eq!(hit.path.as_str(), format!("sessions/{quiet}.md"));
        assert_eq!(details.observation_rank, Some(2));
        if name == "alice" {
            assert_eq!(details.observation_ids, vec![id]);
            assert!(hit.snippet.contains("Thursday"));
        } else {
            assert!(details.observation_ids.is_empty());
            assert!(hit.snippet.contains("Decision"));
            assert!(!hit.snippet.contains("Thursday"));
        }
    }
}

/// The self-service purge checks exact ownership in the writer transaction,
/// including previews; shared legacy rows are readable but never user-deletable.
#[tokio::test]
async fn owned_session_purge_refuses_foreign_shared_and_wrong_scope_sessions() {
    use ai_memory_core::IdentityKey;
    use ai_memory_store::{Compaction, PurgeMode};
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let user = store
        .writer
        .create_human_user(
            NewUser {
                username: "purge-alice".into(),
                name: None,
                email: None,
            },
            ai_memory_core::UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    let other = store
        .writer
        .get_or_create_project(ws, "other", None)
        .await
        .unwrap();
    let mut sessions = Vec::new();
    for owner in [Some("user:purge-alice"), Some("user:purge-bob"), None] {
        let sid = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::Codex,
                cwd: None,
                actor_user: owner.map(str::to_string),
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        sessions.push(sid);
    }
    for mode in [PurgeMode::Preview, PurgeMode::Commit] {
        for (project, sid) in [
            (proj, sessions[1]),
            (proj, sessions[2]),
            (other, sessions[0]),
        ] {
            let result = store
                .writer
                .purge_owned_session(
                    ws,
                    project,
                    sid,
                    IdentityKey::User("purge-alice".into()),
                    Some(user),
                    mode,
                )
                .await;
            assert!(matches!(result, Err(StoreError::NotFound(_))));
            assert!(
                store
                    .reader
                    .session_summary_scoped(ws, proj, sid, OwnerFilter::Any)
                    .await
                    .unwrap()
                    .is_some()
            );
        }
    }
    store
        .writer
        .purge_owned_session(
            ws,
            proj,
            sessions[0],
            IdentityKey::User("purge-alice".into()),
            Some(user),
            PurgeMode::Preview,
        )
        .await
        .unwrap();
    assert!(
        store
            .reader
            .session_summary_scoped(ws, proj, sessions[0], OwnerFilter::Any)
            .await
            .unwrap()
            .is_some()
    );
    // Simulate a grant revoked after the HTTP preflight: the writer must refuse.
    store
        .writer
        .set_access_mode(proj, ai_memory_store::AccessMode::Restricted)
        .await
        .unwrap();
    assert!(matches!(
        store
            .writer
            .purge_owned_session(
                ws,
                proj,
                sessions[0],
                IdentityKey::User("purge-alice".into()),
                Some(user),
                PurgeMode::Commit
            )
            .await,
        Err(StoreError::Forbidden(_))
    ));
    store
        .writer
        .set_access_mode(proj, ai_memory_store::AccessMode::Open)
        .await
        .unwrap();
    store
        .writer
        .purge_owned_session(
            ws,
            proj,
            sessions[0],
            IdentityKey::User("purge-alice".into()),
            Some(user),
            PurgeMode::Commit,
        )
        .await
        .unwrap();
    assert!(
        store
            .reader
            .session_summary_scoped(ws, proj, sessions[0], OwnerFilter::Any)
            .await
            .unwrap()
            .is_none()
    );
    // Admin control remains able to purge an ownerless legacy session.
    store
        .writer
        .purge_session(
            ws,
            proj,
            sessions[2],
            Some(user),
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn owned_session_purge_refuses_cross_project_cascades_with_admin_control() {
    use ai_memory_core::{IdentityKey, NewObservation, ObservationKind, Sanitized, Sanitizer};
    use ai_memory_store::{Compaction, PurgeMode};
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let user = store
        .writer
        .create_human_user(
            NewUser {
                username: "cascade-alice".into(),
                name: None,
                email: None,
            },
            ai_memory_core::UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    let foreign = store
        .writer
        .get_or_create_project(ws, "foreign", None)
        .await
        .unwrap();
    let sid = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: sid,
            workspace_id: ws,
            project_id: proj,
            agent_kind: AgentKind::Codex,
            cwd: None,
            actor_user: Some("user:cascade-alice".into()),
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    let observation = NewObservation {
        session_id: sid,
        workspace_id: ws,
        project_id: foreign,
        kind: ObservationKind::UserPrompt,
        extension: None,
        source_event: None,
        title: "foreign record".into(),
        body: "must survive a self-service purge".into(),
        importance: 5,
        occurred_at: None,
        file_path: None,
        trust_class: None,
    };
    store
        .writer
        .insert_observation(Sanitized::new(observation, &Sanitizer::default()))
        .await
        .unwrap();
    for mode in [PurgeMode::Preview, PurgeMode::Commit] {
        assert!(matches!(
            store
                .writer
                .purge_owned_session(
                    ws,
                    proj,
                    sid,
                    IdentityKey::User("cascade-alice".into()),
                    Some(user),
                    mode
                )
                .await,
            Err(StoreError::InvalidState(_))
        ));
        assert_eq!(
            store
                .reader
                .observations_for_session(sid)
                .await
                .unwrap()
                .len(),
            1
        );
    }
    let preview = store
        .writer
        .purge_session(
            ws,
            proj,
            sid,
            Some(user),
            Compaction::Skip,
            PurgeMode::Preview,
        )
        .await
        .unwrap();
    assert_eq!(preview.collateral_observations_deleted, 1);
    store
        .writer
        .purge_session(
            ws,
            proj,
            sid,
            Some(user),
            Compaction::Skip,
            PurgeMode::Commit,
        )
        .await
        .unwrap();
    assert!(
        store
            .reader
            .observations_for_session(sid)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Open feedback findings ignore feedback attached to expired pages.
#[tokio::test]
async fn open_feedback_findings_ignores_expired_pages() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let live = page(ws, proj, "notes/live.md", "Live", "active content");
    store.writer.upsert_page(live).await.unwrap();

    let mut expired = page(ws, proj, "notes/expired.md", "Expired", "expired content");
    expired.expires_at = Some(jiff::Timestamp::from_second(1).unwrap());
    store.writer.upsert_page(expired).await.unwrap();

    store
        .writer
        .record_page_feedback(
            ws,
            proj,
            PagePath::new("notes/live.md").unwrap(),
            FeedbackKind::Stale,
            Some("live page is stale".to_string()),
            None,
            DecayParams::default(),
        )
        .await
        .unwrap();

    store
        .writer
        .record_page_feedback(
            ws,
            proj,
            PagePath::new("notes/expired.md").unwrap(),
            FeedbackKind::Wrong,
            Some("expired page was wrong".to_string()),
            None,
            DecayParams::default(),
        )
        .await
        .unwrap();

    let findings = store.reader.open_feedback_findings(ws, proj).await.unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].path, "notes/live.md");
    assert_eq!(findings[0].kind, "stale");
    assert_eq!(findings[0].reason.as_deref(), Some("live page is stale"));
}

/// A link authored by a superseded page version is not a reference.
/// `replace_links_in_tx` deletes rows only for the new version's id, so v1's
/// row survives an edit, and `refresh_incoming_links_for_path` repoints it at
/// the new latest id without filtering on `is_latest` — so without a join to a
/// live source page, a link the author removed still answers for its target.
#[tokio::test]
async fn memory_health_orphans_ignore_links_from_a_superseded_version() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    store
        .writer
        .upsert_page(page(ws, proj, "notes/b.md", "B", "target"))
        .await
        .unwrap();

    // a.md v1 links b.md.
    let mut a_v1 = page(ws, proj, "notes/a.md", "A", "see b");
    a_v1.links = vec![ai_memory_core::LinkTarget {
        workspace: None,
        project: None,
        path: PagePath::new("notes/b.md").unwrap(),
        relation: None,
    }];
    store.writer.upsert_page(a_v1).await.unwrap();

    // Control: while the link is live, b.md is not an orphan.
    let (_, _, linked_orphans) = store
        .reader
        .memory_health_for_project(ws, proj)
        .await
        .unwrap();
    assert_eq!(
        linked_orphans, 0,
        "with a live inbound link neither page is an orphan"
    );

    // a.md v2 drops the link; v1's row survives, repointed at b.md's latest id.
    store
        .writer
        .upsert_page(page(ws, proj, "notes/a.md", "A", "no link now"))
        .await
        .unwrap();

    let (_, _, orphans) = store
        .reader
        .memory_health_for_project(ws, proj)
        .await
        .unwrap();
    assert_eq!(
        orphans, 2,
        "both pages are orphans once the only link is gone from the latest version"
    );

    let detail = store
        .reader
        .health_detail_for_project(ws, proj, 10)
        .await
        .unwrap();
    let orphan_paths: Vec<&str> = detail.orphans.iter().map(|p| p.path.as_str()).collect();
    assert!(
        orphan_paths.contains(&"notes/b.md"),
        "b.md lost its only inbound link and must be listed: {orphan_paths:?}"
    );
}

/// A link authored by a TTL-expired page is not a reference either, and the
/// workspace-wide health queries (which bind no project) agree with the
/// project-scoped ones. A live link to a second target is the control.
#[tokio::test]
async fn memory_health_orphans_ignore_links_from_an_expired_page() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let link_to = |path: &str| ai_memory_core::LinkTarget {
        workspace: None,
        project: None,
        path: PagePath::new(path).unwrap(),
        relation: None,
    };

    for path in ["notes/expired_target.md", "notes/live_target.md"] {
        store
            .writer
            .upsert_page(page(ws, proj, path, path, "target"))
            .await
            .unwrap();
    }
    let mut expired_source = page(ws, proj, "notes/expired_source.md", "E", "see target");
    expired_source.links = vec![link_to("notes/expired_target.md")];
    expired_source.expires_at = Some(jiff::Timestamp::from_second(1).unwrap());
    store.writer.upsert_page(expired_source).await.unwrap();
    let mut live_source = page(ws, proj, "notes/live_source.md", "L", "see target");
    live_source.links = vec![link_to("notes/live_target.md")];
    store.writer.upsert_page(live_source).await.unwrap();

    let (_, _, orphans) = store
        .reader
        .memory_health_for_workspace(ws, None)
        .await
        .unwrap();
    assert_eq!(
        orphans, 1,
        "only the target of the expired page's link is an orphan"
    );

    let detail = store
        .reader
        .health_detail_for_workspace(ws, 10, None)
        .await
        .unwrap();
    let orphan_paths: Vec<&str> = detail.orphans.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(orphan_paths, ["notes/expired_target.md"]);
}

/// Memory health counts and detail lists ignore TTL-expired pages.
#[tokio::test]
async fn memory_health_ignores_expired_pages() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let past_time = jiff::Timestamp::from_second(1).unwrap();

    // 1. Live episodic page and expired episodic page.
    let mut live_stale = page(ws, proj, "notes/live_stale.md", "LiveStale", "content");
    live_stale.tier = Tier::Episodic;
    store.writer.upsert_page(live_stale).await.unwrap();

    let mut expired_stale = page(
        ws,
        proj,
        "notes/expired_stale.md",
        "ExpiredStale",
        "content",
    );
    expired_stale.tier = Tier::Episodic;
    expired_stale.expires_at = Some(past_time);
    store.writer.upsert_page(expired_stale).await.unwrap();

    // 2. Duplicate titles: one live page and one expired page sharing title "SameTitle".
    let live_dup = page(ws, proj, "notes/live_dup.md", "SameTitle", "content");
    store.writer.upsert_page(live_dup).await.unwrap();

    let mut expired_dup = page(ws, proj, "notes/expired_dup.md", "SameTitle", "content");
    expired_dup.expires_at = Some(past_time);
    store.writer.upsert_page(expired_dup).await.unwrap();

    // 3. Orphans: live_stale and live_dup have no links.
    // An expired orphan page should not be counted or listed as an orphan.
    let mut expired_orphan = page(
        ws,
        proj,
        "notes/expired_orphan.md",
        "ExpiredOrphan",
        "content",
    );
    expired_orphan.expires_at = Some(past_time);
    store.writer.upsert_page(expired_orphan).await.unwrap();

    // Set updated_at on the episodic pages to 60 days ago so they qualify as stale (< 30 days).
    let sixty_days_ago_us = jiff::Timestamp::now().as_microsecond() - 60 * 86_400 * 1_000_000;
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute(
        "UPDATE pages SET updated_at = ?1 WHERE path IN ('notes/live_stale.md', 'notes/expired_stale.md')",
        rusqlite::params![sixty_days_ago_us],
    )
    .unwrap();

    // Workspace-level health counts and detail:
    let (stale, dups, orphans) = store
        .reader
        .memory_health_for_workspace(ws, None)
        .await
        .unwrap();
    assert_eq!(
        stale, 1,
        "only live_stale is counted, expired_stale is ignored"
    );
    assert_eq!(
        dups, 0,
        "SameTitle has only one live page, expired_dup is ignored"
    );
    assert_eq!(
        orphans, 2,
        "only live_stale and live_dup are orphans; expired_orphan is ignored"
    );

    let detail = store
        .reader
        .health_detail_for_workspace(ws, 10, None)
        .await
        .unwrap();
    assert_eq!(detail.stale.len(), 1);
    assert_eq!(detail.stale[0].path, "notes/live_stale.md");
    assert!(detail.duplicates.is_empty());
    let orphan_paths: Vec<&str> = detail.orphans.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(
        orphan_paths,
        vec!["notes/live_dup.md", "notes/live_stale.md"]
    );

    // Project-level health counts and detail:
    let (p_stale, p_dups, p_orphans) = store
        .reader
        .memory_health_for_project(ws, proj)
        .await
        .unwrap();
    assert_eq!(p_stale, 1);
    assert_eq!(p_dups, 0);
    assert_eq!(p_orphans, 2);

    let p_detail = store
        .reader
        .health_detail_for_project(ws, proj, 10)
        .await
        .unwrap();
    assert_eq!(p_detail.stale.len(), 1);
    assert_eq!(p_detail.stale[0].path, "notes/live_stale.md");
    assert!(p_detail.duplicates.is_empty());
    assert_eq!(p_detail.orphans.len(), 2);
}

/// The briefing's `pages_latest` must agree with the page lists in the same
/// snapshot: an expired page is hidden from every one of them, so counting it
/// in the headline makes the brief advertise a page the agent cannot reach.
#[tokio::test]
async fn briefing_pages_latest_ignores_expired_pages() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    store
        .writer
        .upsert_page(page(ws, proj, "notes/live.md", "Live", "content"))
        .await
        .unwrap();
    let mut expired = page(ws, proj, "notes/expired.md", "Expired", "content");
    expired.expires_at = Some(jiff::Timestamp::from_second(1).unwrap());
    store.writer.upsert_page(expired).await.unwrap();

    let live_pages = store
        .reader
        .list_unexpired_pages("acme", "shared-app")
        .await
        .unwrap();
    assert_eq!(live_pages.len(), 1, "one of the two pages is expired");

    let project = store
        .reader
        .briefing_for_project(ws, proj, 5, ai_memory_core::OwnerFilter::Any, false)
        .await
        .unwrap();
    assert_eq!(
        project.counts.pages_latest,
        live_pages.len() as u64,
        "project pages_latest counts only the unexpired latest page"
    );
    assert_eq!(
        project.recent_pages.len(),
        1,
        "control: the list the count is supposed to agree with holds one page"
    );
    // Control: the all-versions total is deliberately TTL-blind, so a fix that
    // merely broke both counts the same way cannot satisfy this test.
    assert_eq!(
        project.counts.pages_all, 2,
        "control: pages_all stays the raw all-versions total"
    );

    let workspace = store
        .reader
        .briefing_for_workspace(ws, 5, ai_memory_core::OwnerFilter::Any, None)
        .await
        .unwrap();
    assert_eq!(workspace.counts.pages_latest, 1);
    assert_eq!(workspace.counts.pages_all, 2);

    let global = store
        .reader
        .briefing(5, ai_memory_core::OwnerFilter::Any)
        .await
        .unwrap();
    assert_eq!(global.counts.pages_latest, 1);
    assert_eq!(global.counts.pages_all, 2);
}

/// The briefing's activity windows are what an agent calibrates verbosity
/// against, and `recent_pages` in the same snapshot already hides TTL-expired
/// pages. A page written today with an expiry an hour ago must not make the
/// project look active.
#[tokio::test]
async fn briefing_activity_windows_ignore_expired_pages() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;

    let mut expired = page(ws, proj, "notes/expired.md", "Expired", "content");
    expired.expires_at = Some(jiff::Timestamp::from_second(1).unwrap());
    store.writer.upsert_page(expired).await.unwrap();

    let project = store
        .reader
        .briefing_for_project(ws, proj, 5, ai_memory_core::OwnerFilter::Any, false)
        .await
        .unwrap();
    assert!(
        project.recent_pages.is_empty(),
        "control: the only page in the window is already hidden from the list"
    );
    assert_eq!(
        project.activity_7d.pages_updated, 0,
        "the expired page does not count as 7-day project activity"
    );
    assert_eq!(project.activity_30d.pages_updated, 0);

    let workspace = store
        .reader
        .briefing_for_workspace(ws, 5, ai_memory_core::OwnerFilter::Any, None)
        .await
        .unwrap();
    assert_eq!(workspace.activity_7d.pages_updated, 0);
    assert_eq!(workspace.activity_30d.pages_updated, 0);

    let global = store
        .reader
        .briefing(5, ai_memory_core::OwnerFilter::Any)
        .await
        .unwrap();
    assert_eq!(global.activity_7d.pages_updated, 0);
    assert_eq!(global.activity_30d.pages_updated, 0);

    // Control: a live page written in the same window still counts, so the
    // guard cannot pass by zeroing the counter outright.
    store
        .writer
        .upsert_page(page(ws, proj, "notes/live.md", "Live", "content"))
        .await
        .unwrap();
    let project = store
        .reader
        .briefing_for_project(ws, proj, 5, ai_memory_core::OwnerFilter::Any, false)
        .await
        .unwrap();
    assert_eq!(project.activity_7d.pages_updated, 1);
    assert_eq!(project.activity_30d.pages_updated, 1);
    let workspace = store
        .reader
        .briefing_for_workspace(ws, 5, ai_memory_core::OwnerFilter::Any, None)
        .await
        .unwrap();
    assert_eq!(workspace.activity_7d.pages_updated, 1);
    let global = store
        .reader
        .briefing(5, ai_memory_core::OwnerFilter::Any)
        .await
        .unwrap();
    assert_eq!(global.activity_7d.pages_updated, 1);
}

/// Multiple concurrent sessions of the same human operator under
/// `ActiveProjectMode::PerActor` must isolate active project pointers
/// per `(user, session_id)` tuple.
///
/// Mappings must not leak across session IDs:
/// 1. Unscoped read resolution resolves each session to its own project with
///    `ScopeSource::Session`.
/// 2. An unbound session of the same operator fails closed on write with
///    `AmbiguousUnscopedWrite` and falls back on read with `ScopeSource::DefaultAfterMismatch`
///    (invariant: never silently guess or leak another session's project).
/// 3. Updating the active project in Session 1 leaves Session 2's pointer intact.
/// 4. Concurrent unscoped writes and reads land in the respective projects without
///    cross-scope contamination.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_operator_multiple_sessions_isolate_active_project_pointers_and_resolution() {
    use ai_memory_core::{ActiveProject, ActiveProjectMode, ActorKey};
    use ai_memory_store::{ProjectPrincipal, ScopeResolutionError, ScopeResolver, ScopeSource};
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("acme".to_string())
        .await
        .unwrap();
    store
        .writer
        .set_new_project_mode(ai_memory_store::AccessMode::Restricted)
        .await
        .unwrap();

    let proj_alpha = store
        .writer
        .get_or_create_project(ws, "project-alpha".to_string(), None)
        .await
        .unwrap();
    let proj_beta = store
        .writer
        .get_or_create_project(ws, "project-beta".to_string(), None)
        .await
        .unwrap();
    let proj_gamma = store
        .writer
        .get_or_create_project(ws, "project-gamma".to_string(), None)
        .await
        .unwrap();

    let alice = store
        .writer
        .create_human_user(
            NewUser {
                username: "alice-multisession".into(),
                name: Some("Alice".into()),
                email: None,
            },
            ai_memory_core::UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();

    for proj in [proj_alpha, proj_beta, proj_gamma] {
        store
            .writer
            .grant_memory(alice, proj, ai_memory_store::GrantLevel::Write, None)
            .await
            .unwrap();
    }

    let active = ActiveProject::with_config(
        ActiveProjectMode::PerActor,
        Duration::from_secs(60),
        ai_memory_core::DEFAULT_MAX_ENTRIES,
    );

    let alice_session_1 = ActorKey {
        user: Some(operator("alice-multisession")),
        session_id: Some("session-alpha".into()),
    };
    let alice_session_2 = ActorKey {
        user: Some(operator("alice-multisession")),
        session_id: Some("session-beta".into()),
    };
    let alice_session_unbound = ActorKey {
        user: Some(operator("alice-multisession")),
        session_id: Some("session-fresh".into()),
    };

    active.set_for(&alice_session_1, ws, proj_alpha, false);
    active.set_for(&alice_session_2, ws, proj_beta, false);

    assert_eq!(active.get_for(&alice_session_1), Some((ws, proj_alpha)));
    assert_eq!(active.get_for(&alice_session_2), Some((ws, proj_beta)));

    let resolve_read = |actor: ActorKey| {
        let reader = store.reader.clone();
        let active = active.clone();
        async move {
            ScopeResolver::new(&reader, ws, proj_alpha)
                .with_active_project(&active)
                .with_project_authz(ProjectPrincipal::user(alice), true)
                .resolve_read_args_traced(None, None, &actor)
                .await
        }
    };

    let resolve_write = |actor: ActorKey| {
        let reader = store.reader.clone();
        let writer = store.writer.clone();
        let active = active.clone();
        async move {
            ScopeResolver::new(&reader, ws, proj_alpha)
                .with_writer(&writer)
                .with_active_project(&active)
                .with_project_authz(ProjectPrincipal::user(alice), true)
                .resolve_write_args(None, None, &actor)
                .await
        }
    };

    let (res_1, res_2) = tokio::join!(
        resolve_read(alice_session_1.clone()),
        resolve_read(alice_session_2.clone()),
    );
    let (scope_1, source_1) = res_1.unwrap();
    let (scope_2, source_2) = res_2.unwrap();

    assert_eq!(scope_1.project_id, proj_alpha);
    assert_eq!(source_1, ScopeSource::Session);
    assert_eq!(scope_2.project_id, proj_beta);
    assert_eq!(source_2, ScopeSource::Session);

    let write_unbound = resolve_write(alice_session_unbound.clone()).await;
    assert!(
        matches!(
            write_unbound,
            Err(ScopeResolutionError::AmbiguousUnscopedWrite)
        ),
        "an unbound session of an operator with active sessions must fail closed with AmbiguousUnscopedWrite: {write_unbound:?}"
    );
    let (read_unbound_scope, read_unbound_source) =
        resolve_read(alice_session_unbound.clone()).await.unwrap();
    assert_eq!(read_unbound_scope.project_id, proj_alpha);
    assert_eq!(
        read_unbound_source,
        ScopeSource::DefaultAfterMismatch,
        "an unbound session on read must fall back to the default scope with DefaultAfterMismatch rather than leaking another session's project"
    );

    active.set_for(&alice_session_1, ws, proj_gamma, false);
    assert_eq!(active.get_for(&alice_session_1), Some((ws, proj_gamma)));
    assert_eq!(
        active.get_for(&alice_session_2),
        Some((ws, proj_beta)),
        "session 1 pointer mutation must not move session 2's pointer"
    );

    let (scope_1_shifted, _) = resolve_read(alice_session_1.clone()).await.unwrap();
    let (scope_2_steady, _) = resolve_read(alice_session_2.clone()).await.unwrap();
    assert_eq!(scope_1_shifted.project_id, proj_gamma);
    assert_eq!(scope_2_steady.project_id, proj_beta);

    let (write_1, write_2) = tokio::join!(
        resolve_write(alice_session_1.clone()),
        resolve_write(alice_session_2.clone()),
    );
    let write_1 = write_1.unwrap();
    let write_2 = write_2.unwrap();

    assert_eq!(write_1.scope.project_id, proj_gamma);
    assert_eq!(write_2.scope.project_id, proj_beta);

    store
        .writer
        .upsert_page(page(
            ws,
            write_1.scope.project_id,
            "notes/session.md",
            "Gamma Session",
            "written from session 1",
        ))
        .await
        .unwrap();

    store
        .writer
        .upsert_page(page(
            ws,
            write_2.scope.project_id,
            "notes/session.md",
            "Beta Session",
            "written from session 2",
        ))
        .await
        .unwrap();

    let body_gamma = store
        .reader
        .page_body_by_ids(ws, proj_gamma, "notes/session.md")
        .await
        .unwrap()
        .unwrap();
    assert!(body_gamma.body.contains("written from session 1"));

    let body_beta = store
        .reader
        .page_body_by_ids(ws, proj_beta, "notes/session.md")
        .await
        .unwrap()
        .unwrap();
    assert!(body_beta.body.contains("written from session 2"));
}

#[tokio::test]
async fn interrupted_recovery_refuses_foreign_scope_owner_and_receiver_with_controls() {
    use ai_memory_core::{NewObservation, ObservationKind, Sanitized, Sanitizer};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (workspace, project) = scope(&store).await;
    let sibling = store
        .writer
        .get_or_create_project(workspace, "sibling", None)
        .await
        .unwrap();
    let other_workspace = store.writer.get_or_create_workspace("other").await.unwrap();
    let other_project = store
        .writer
        .get_or_create_project(other_workspace, "shared-app", None)
        .await
        .unwrap();
    let mut sessions = Vec::new();
    for (index, (ws, proj, owner)) in [
        (workspace, project, "alice"),
        (workspace, sibling, "alice"),
        (other_workspace, other_project, "alice"),
        (workspace, project, "bob"),
    ]
    .into_iter()
    .enumerate()
    {
        let session = SessionId::new();
        let occurred = 1_790_812_800_000_i64 + i64::try_from(index).unwrap() * 1_000;
        store
            .writer
            .begin_session(NewSession {
                occurred_at: Some(occurred),
                id: session,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::Codex,
                cwd: Some("/repo".into()),
                actor_user: Some(operator(owner)),
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    occurred_at: Some(occurred),
                    session_id: session,
                    workspace_id: ws,
                    project_id: proj,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: format!("{owner} unfinished task"),
                    body: format!("private evidence {index}"),
                    importance: 5,
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
        sessions.push(session);
    }

    let alice = OwnerFilter::User(operator("alice"));
    let own = store
        .reader
        .latest_interrupted_session_candidate(workspace, project, alice.clone(), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        own.session_id, sessions[0],
        "newer foreign scope and owner rows must not replace the legitimate candidate"
    );
    assert!(
        store
            .reader
            .latest_interrupted_session_candidate(workspace, project, alice, Some(sessions[0]))
            .await
            .unwrap()
            .is_none(),
        "the receiver cannot recover its own observations"
    );
    assert!(
        store
            .reader
            .latest_interrupted_session_candidate(other_workspace, project, OwnerFilter::Any, None)
            .await
            .unwrap()
            .is_none(),
        "a project id under a foreign workspace must fail closed"
    );
    assert!(
        store
            .reader
            .latest_interrupted_session_candidate(
                workspace,
                project,
                OwnerFilter::Unattributed,
                None
            )
            .await
            .unwrap()
            .is_none(),
        "an unattributed caller cannot read owned recovery evidence"
    );
    let root = store
        .reader
        .latest_interrupted_session_candidate(workspace, project, OwnerFilter::Any, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        root.session_id, sessions[3],
        "an authorized unfiltered caller can read the newer home session"
    );
    let foreign_control = store
        .reader
        .latest_interrupted_session_candidate(
            other_workspace,
            other_project,
            OwnerFilter::User(operator("alice")),
            None,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(foreign_control.session_id, sessions[2]);
}

/// One session id can carry work and handoffs in several scopes. Neither may
/// decide recovery in another scope: foreign work must not reopen an ended
/// session here, and a foreign baton must not hide unfinished work here.
#[tokio::test]
async fn interrupted_recovery_ignores_foreign_scope_work_and_batons_with_controls() {
    use ai_memory_core::{NewObservation, ObservationKind, Sanitized, Sanitizer};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (workspace, project) = scope(&store).await;
    let sibling = store
        .writer
        .get_or_create_project(workspace, "sibling", None)
        .await
        .unwrap();
    // Prompts land before or after the wall-clock end and baton timestamps.
    let (before, after) = (1_790_812_800_000_i64, 4_102_444_800_000_000_i64);
    let prompt = |session: SessionId, proj: ProjectId, occurred: i64| {
        Sanitized::new(
            NewObservation {
                occurred_at: Some(occurred),
                session_id: session,
                workspace_id: workspace,
                project_id: proj,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "unfinished task".into(),
                body: "private evidence".into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
            &Sanitizer::builtin(),
        )
    };
    let baton = |session: SessionId, proj: ProjectId| NewHandoff {
        workspace_id: workspace,
        project_id: proj,
        from_agent: AgentKind::Codex,
        to_agent: None,
        from_session_id: Some(session),
        summary: "baton".into(),
        next_steps: Vec::new(),
        open_questions: Vec::new(),
        files_touched: Vec::new(),
        cwd: None,
        owner_user: None,
    };
    let candidate = || async {
        store
            .reader
            .latest_interrupted_session_candidate(workspace, project, OwnerFilter::Any, None)
            .await
            .unwrap()
            .map(|candidate| candidate.session_id)
    };

    let unfinished = open_session(&store, workspace, project, AgentKind::Codex).await;
    store
        .writer
        .insert_observation(prompt(unfinished, project, before))
        .await
        .unwrap();
    store
        .writer
        .insert_handoff(sanitized(baton(unfinished, sibling)))
        .await
        .unwrap();
    assert_eq!(
        candidate().await,
        Some(unfinished),
        "a baton from another scope must not hide unfinished work here"
    );
    store
        .writer
        .insert_handoff(sanitized(baton(unfinished, project)))
        .await
        .unwrap();
    assert_eq!(
        candidate().await,
        None,
        "control: a baton from this scope covers the work"
    );

    let ended = open_session(&store, workspace, project, AgentKind::Codex).await;
    store
        .writer
        .insert_observation(prompt(ended, project, before))
        .await
        .unwrap();
    store.writer.end_session(ended, None).await.unwrap();
    store
        .writer
        .insert_observation(prompt(ended, sibling, after))
        .await
        .unwrap();
    assert_eq!(
        candidate().await,
        None,
        "work in another scope must not reopen a session ended here"
    );
    store
        .writer
        .insert_observation(prompt(ended, project, after))
        .await
        .unwrap();
    assert_eq!(
        candidate().await,
        Some(ended),
        "control: work resumed in this scope reopens it"
    );
}

/// Store one PostToolUse naming `file_path`, at `occurred_at` microseconds.
async fn file_observation(
    store: &Store,
    ws: WorkspaceId,
    proj: ProjectId,
    session: SessionId,
    file_path: Option<&str>,
    occurred_at: i64,
) -> ai_memory_core::ObservationId {
    use ai_memory_core::{NewObservation, ObservationKind, Sanitized, Sanitizer};
    store
        .writer
        .insert_observation(Sanitized::new(
            NewObservation {
                occurred_at: Some(occurred_at),
                session_id: session,
                workspace_id: ws,
                project_id: proj,
                kind: ObservationKind::PostToolUse,
                extension: None,
                source_event: None,
                title: "tool file".into(),
                body: "tool_family: file\noutcome: ok".into(),
                importance: 5,
                file_path: file_path.map(str::to_owned),
                trust_class: None,
            },
            &Sanitizer::default(),
        ))
        .await
        .unwrap()
}

/// #1843: a file path query never crosses a project or a workspace. The same
/// path in a sibling project and in another workspace stays there. Control:
/// the home project returns its own session. Fails with the scope predicate
/// removed from `observations_for_file`.
#[tokio::test]
async fn observations_for_file_never_crosses_a_project_or_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, home) = scope(&store).await;
    let sibling = store
        .writer
        .get_or_create_project(ws, "sibling".to_string(), None)
        .await
        .unwrap();
    let other_ws = store
        .writer
        .get_or_create_workspace("other".to_string())
        .await
        .unwrap();
    let foreign = store
        .writer
        .get_or_create_project(other_ws, "shared-app".to_string(), None)
        .await
        .unwrap();
    let mine = open_session(&store, ws, home, AgentKind::Codex).await;
    file_observation(&store, ws, home, mine, Some("src/lib.rs"), 1_000).await;
    for (w, p) in [(ws, sibling), (other_ws, foreign)] {
        let theirs = open_session(&store, w, p, AgentKind::Codex).await;
        file_observation(&store, w, p, theirs, Some("src/lib.rs"), 2_000).await;
    }

    let hits = store
        .reader
        .observations_for_file(ws, home, OwnerFilter::Any, "src/lib.rs".into(), 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, mine);
}

/// #1843: "this session touched this file" comes from the observation, so it
/// follows the observation's owner, and the owner rule runs before the limit.
/// With `limit = 1`, operator B's newer owned session neither appears for A
/// nor takes A's slot; a shared session is visible to both. Controls: B sees
/// its own session, and `OwnerFilter::Any` sees all three. Fails with the
/// owner clause removed, or applied after the limit.
#[tokio::test]
async fn observations_for_file_follows_the_session_owner_before_the_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let alice = owned_session(&store, ws, proj, Some(operator("alice"))).await;
    let bob = owned_session(&store, ws, proj, Some(operator("bob"))).await;
    let shared = owned_session(&store, ws, proj, None).await;
    file_observation(&store, ws, proj, alice, Some("src/lib.rs"), 1_000).await;
    file_observation(&store, ws, proj, shared, Some("src/lib.rs"), 2_000).await;
    file_observation(&store, ws, proj, bob, Some("src/lib.rs"), 3_000).await;
    let sessions = |owner: OwnerFilter, limit: usize| {
        let reader = store.reader.clone();
        async move {
            reader
                .observations_for_file(ws, proj, owner, "src/lib.rs".into(), limit)
                .await
                .unwrap()
                .into_iter()
                .map(|hit| hit.session_id)
                .collect::<Vec<_>>()
        }
    };

    let as_alice = OwnerFilter::User(operator("alice"));
    assert_eq!(sessions(as_alice.clone(), 1).await, vec![shared]);
    assert_eq!(sessions(as_alice, 10).await, vec![shared, alice]);
    assert_eq!(sessions(OwnerFilter::Unattributed, 10).await, vec![shared]);
    assert_eq!(
        sessions(OwnerFilter::User(operator("bob")), 1).await,
        vec![bob]
    );
    assert_eq!(
        sessions(OwnerFilter::Any, 10).await,
        vec![bob, shared, alice]
    );
}

/// #1843: every entry points at a target an agent can read. A session with
/// a `sessions/<id>.md` page carries it; an open session, or one whose page
/// expired, carries none and is read by `session_id` at `last_offset`,
/// which lands on the newest observation naming the file.
#[tokio::test]
async fn observations_for_file_maps_sessions_to_readable_targets() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let paged = open_session(&store, ws, proj, AgentKind::Codex).await;
    let open = open_session(&store, ws, proj, AgentKind::Codex).await;
    let expired = open_session(&store, ws, proj, AgentKind::Codex).await;
    file_observation(&store, ws, proj, paged, Some("src/lib.rs"), 1_000).await;
    file_observation(&store, ws, proj, open, None, 2_000).await;
    file_observation(&store, ws, proj, open, Some("src/lib.rs"), 3_000).await;
    file_observation(&store, ws, proj, open, None, 4_000).await;
    let newest = file_observation(&store, ws, proj, open, Some("src/lib.rs"), 5_000).await;
    file_observation(&store, ws, proj, open, Some("other.rs"), 6_000).await;
    file_observation(&store, ws, proj, expired, Some("src/lib.rs"), 7_000).await;
    let session_page = |session: SessionId| format!("sessions/{session}.md");
    store
        .writer
        .upsert_page(page(ws, proj, &session_page(paged), "Session", "summary"))
        .await
        .unwrap();
    let mut gone = page(ws, proj, &session_page(expired), "Session", "summary");
    gone.expires_at = Some(jiff::Timestamp::from_second(1).unwrap());
    store.writer.upsert_page(gone).await.unwrap();

    let hits = store
        .reader
        .observations_for_file(ws, proj, OwnerFilter::Any, "src/lib.rs".into(), 10)
        .await
        .unwrap();
    let by_session =
        |session: SessionId| hits.iter().find(|hit| hit.session_id == session).unwrap();
    assert_eq!(hits.len(), 3);
    assert_eq!(
        by_session(paged).page.as_ref().map(PagePath::as_str),
        Some(session_page(paged).as_str())
    );
    assert_eq!(
        by_session(expired).page,
        None,
        "an expired page counts as none"
    );
    let open_hit = by_session(open);
    assert_eq!((open_hit.page.as_ref(), open_hit.hits), (None, 2));
    assert_eq!(open_hit.last_seen.as_microsecond(), 5_000);

    let read = store
        .reader
        .session_observations_scoped(
            ws,
            proj,
            open,
            ai_memory_store::ObservationPage {
                limit: 1,
                offset: usize::try_from(open_hit.last_offset).unwrap(),
                order: ai_memory_store::ObservationOrder::Asc,
                kinds: None,
                query: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(read.records[0].id, newest);
}

/// A refused link names the project already holding the session only when
/// the same operator and harness recorded it there (#1993). Another
/// operator's session, another harness's, or one in the run's own project
/// stays a bare refusal, so the probe never discloses a foreign project.
#[tokio::test]
async fn a_refused_link_names_the_holder_only_for_the_runs_own_operator_and_harness() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default".to_string())
        .await
        .unwrap();
    let old = store
        .writer
        .get_or_create_project(ws, "api".to_string(), None)
        .await
        .unwrap();
    let new = store
        .writer
        .get_or_create_project(ws, "acme-api".to_string(), None)
        .await
        .unwrap();
    let run = store
        .writer
        .prepare_workstream_run(PrepareWorkstreamRun {
            scope_by_id: true,
            workspace_id: ws,
            project_id: new,
            repo_fingerprint: "repo".into(),
            worktree_fingerprint: "worktree".into(),
            cwd: "/repo".into(),
            agent: AgentKind::ClaudeCode,
            automatic_harness: false,
            available_agents: Vec::new(),
            selection: WorkstreamSelection::Current,
            lease_owner: "launcher".into(),
        })
        .await
        .unwrap();
    let begin = async |native: &str, project, agent_kind, actor_user: Option<&str>| {
        store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: SessionId::from_native(native),
                workspace_id: ws,
                project_id: project,
                agent_kind,
                cwd: Some("/repo".into()),
                actor_user: actor_user.map(operator),
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
    };
    begin("mine-old", old, AgentKind::ClaudeCode, None).await;
    begin("theirs-old", old, AgentKind::ClaudeCode, Some("mallory")).await;
    begin("codex-old", old, AgentKind::Codex, None).await;
    begin("mine-new", new, AgentKind::ClaudeCode, None).await;
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute(
        "UPDATE projects SET legacy_name = 'api' WHERE id = ?1",
        [new.as_bytes()],
    )
    .unwrap();
    drop(conn);
    let holder = async |native: &str| {
        store
            .reader
            .managed_run_native_session_holder(run.run_id, native.into())
            .await
            .unwrap()
    };

    // The violation: the session sits in another project, so the link is
    // refused; the holder is the operator's own old project.
    assert!(
        !store
            .writer
            .link_managed_run_session(run.run_id, AgentKind::ClaudeCode, "mine-old")
            .await
            .unwrap()
    );
    let mine = holder("mine-old")
        .await
        .expect("own split session is named");
    assert_eq!(
        (
            mine.project.as_str(),
            mine.project_id,
            mine.run_project.as_str()
        ),
        ("api", old, "acme-api")
    );
    assert_eq!(mine.run_legacy_name.as_deref(), Some("api"));
    assert_eq!((mine.run_sessions, mine.run_pages), (1, 0));

    // Adversarial: another operator's and another harness's sessions in
    // that same project are never named.
    assert_eq!(holder("theirs-old").await, None);
    assert_eq!(holder("codex-old").await, None);
    // Control: a session already in the run's project, and one never
    // recorded, are not splits.
    assert_eq!(holder("mine-new").await, None);
    assert_eq!(holder("never-seen").await, None);
}

/// #2023: a hook event that names a session under another agent is refused
/// with the bound agent, so the client can tell what went wrong — but only
/// once the owner check has admitted the caller. Another operator naming the
/// same session id under any agent still gets the opaque collision, which
/// says nothing about whose session it is or which harness holds it.
#[tokio::test]
async fn agent_mismatch_names_the_bound_agent_only_to_an_admitted_owner() {
    use ai_memory_core::{NewObservation, ObservationKind, Sanitized, Sanitizer};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let alice = operator("alice");
    let session = |id: SessionId, agent_kind: AgentKind, owner: Option<&str>| NewSession {
        occurred_at: None,
        id,
        workspace_id: ws,
        project_id: proj,
        agent_kind,
        cwd: Some("/repo".into()),
        actor_user: owner.map(str::to_owned),
        origin: None,
        lineage: None,
    };
    let event = |id: SessionId| {
        Sanitized::new(
            NewObservation {
                occurred_at: None,
                session_id: id,
                workspace_id: ws,
                project_id: proj,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "tool".into(),
                body: "body".into(),
                importance: 3,
                file_path: None,
                trust_class: None,
            },
            &Sanitizer::builtin(),
        )
    };
    let admit = |new: NewSession, filter: OwnerFilter| {
        let id = new.id;
        store
            .writer
            .admit_hook_session_event(new, event(id), filter, None, None)
    };

    let owned = SessionId::new();
    admit(
        session(owned, AgentKind::ClaudeCode, Some(&alice)),
        OwnerFilter::User(alice.clone()),
    )
    .await
    .unwrap();

    // Another operator, under the bound agent and under another one: opaque.
    for agent in [AgentKind::ClaudeCode, AgentKind::Dsh] {
        let refused = admit(
            session(owned, agent, Some(&operator("bob"))),
            OwnerFilter::User(operator("bob")),
        )
        .await;
        assert!(
            matches!(refused, Err(StoreError::SessionCollision)),
            "a foreign owner must not learn the bound agent ({agent:?}): {refused:?}"
        );
    }
    // The owner under another agent learns which agent holds the session.
    let mismatch = admit(
        session(owned, AgentKind::Dsh, Some(&alice)),
        OwnerFilter::User(alice.clone()),
    )
    .await;
    assert!(
        matches!(
            mismatch,
            Err(StoreError::SessionAgentMismatch {
                bound: AgentKind::ClaudeCode
            })
        ),
        "{mismatch:?}"
    );

    // A shared (unowned) session is everyone's, so any caller may learn it.
    let shared = SessionId::new();
    admit(
        session(shared, AgentKind::ClaudeCode, None),
        OwnerFilter::Unattributed,
    )
    .await
    .unwrap();
    assert!(matches!(
        admit(
            session(shared, AgentKind::Dsh, Some(&operator("bob"))),
            OwnerFilter::User(operator("bob")),
        )
        .await,
        Err(StoreError::SessionAgentMismatch {
            bound: AgentKind::ClaudeCode
        })
    ));

    // Control: the owner under the bound agent is stored; no refusal stored
    // anything.
    admit(
        session(owned, AgentKind::ClaudeCode, Some(&alice)),
        OwnerFilter::User(alice.clone()),
    )
    .await
    .unwrap();
    let stored = store
        .reader
        .with_conn(move |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM observations WHERE session_id = ?1",
                [owned.as_bytes()],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(stored, 2, "only the owner's two same-agent events land");
}

/// #2014: an explicit handoff that records its source session is not held back
/// while that session is still at work, as an automatic baton is: the agent
/// wrote it on purpose for the next session. It is still claimed exactly once.
#[tokio::test]
async fn an_explicit_handoff_from_a_live_session_is_delivered_and_claimed_once() {
    use ai_memory_core::{NewObservation, ObservationKind, Sanitized, Sanitizer};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let source = open_session(&store, ws, proj, AgentKind::ClaudeCode).await;
    store
        .writer
        .insert_observation(Sanitized::new(
            NewObservation {
                session_id: source,
                workspace_id: ws,
                project_id: proj,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "prompt".into(),
                body: "still working".into(),
                importance: 5,
                occurred_at: None,
                file_path: None,
                trust_class: None,
            },
            &Sanitizer::builtin(),
        ))
        .await
        .unwrap();
    let baton = |summary: &str| NewHandoff {
        workspace_id: ws,
        project_id: proj,
        from_session_id: Some(source),
        from_agent: AgentKind::ClaudeCode,
        to_agent: None,
        cwd: Some("/repo".into()),
        summary: summary.into(),
        open_questions: Vec::new(),
        next_steps: Vec::new(),
        files_touched: Vec::new(),
        owner_user: None,
    };
    let cutoff = jiff::Timestamp::now() - jiff::SignedDuration::from_mins(10);
    let startup = || {
        store.reader.startup_handoff(
            ws,
            proj,
            Some("/repo".into()),
            OwnerFilter::Any,
            cutoff,
            None,
        )
    };

    // Control: the busy session's automatic baton is not offered.
    store
        .writer
        .checkpoint_session_handoff(sanitized(baton("checkpoint")))
        .await
        .unwrap()
        .unwrap();
    assert!(startup().await.unwrap().is_none());

    let explicit = store
        .writer
        .insert_manual_handoff(sanitized(baton("explicit")), false)
        .await
        .unwrap();
    let offered = startup().await.unwrap().expect("the explicit handoff");
    assert_eq!(offered.scope.id, explicit);

    let claim = |receiver| HandoffAcceptance {
        handoff_id: explicit,
        workspace_id: ws,
        project_id: proj,
        accepting_agent: AgentKind::Codex,
        accepting_session: Some(receiver),
        accepting_user: None,
        owner_filter: OwnerFilter::Any,
        receiving_cwd: Some("/repo".into()),
    };
    let first = open_session(&store, ws, proj, AgentKind::Codex).await;
    let delivered = store
        .writer
        .accept_startup_context(Some(claim(first)), None, None, cutoff)
        .await
        .unwrap();
    assert!(
        delivered.handoff_accepted,
        "a busy source keeps no explicit baton"
    );
    let second = open_session(&store, ws, proj, AgentKind::Codex).await;
    let again = store
        .writer
        .accept_startup_context(Some(claim(second)), None, None, cutoff)
        .await
        .unwrap();
    assert!(!again.handoff_accepted, "claimed exactly once");
}

/// #2113: a directly-launched (hook-attached) session renews its own run's lease
/// by native session id, and the renewal is strictly bounded to its own scope
/// and operator. Dropping the owner or `(workspace, project)` predicate in
/// `renew_attached_lease` would let any session hold another operator's or
/// project's workstream lease — so each foreign probe below must return `None`
/// while the legitimate control renews. A finished/released run is terminal and
/// is never revived by a late event.
#[tokio::test]
async fn an_attached_lease_renews_only_within_its_own_scope_and_operator() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let other_proj = store
        .writer
        .get_or_create_project(ws, "other-app", None)
        .await
        .unwrap();
    let alice = operator("alice");
    let bob = operator("bob");
    let prepare = |project_id, lease_owner: &str| PrepareWorkstreamRun {
        scope_by_id: false,
        workspace_id: ws,
        project_id,
        repo_fingerprint: format!("repo-{project_id}"),
        worktree_fingerprint: format!("worktree-{project_id}"),
        cwd: format!("/repo/{project_id}"),
        agent: AgentKind::ClaudeCode,
        automatic_harness: false,
        available_agents: Vec::new(),
        selection: WorkstreamSelection::New("attached".into()),
        lease_owner: lease_owner.into(),
    };
    const IDLE: i64 = 900 * 1_000_000;

    // Alice's directly-launched Claude session attaches and links its native
    // session, exactly as a hook-driven SessionStart would.
    let run = store
        .writer
        .prepare_workstream_run_owned(prepare(proj, "hook:host:sess-a"), Some(alice.clone()))
        .await
        .unwrap();
    assert!(
        store
            .writer
            .link_managed_run_session(run.run_id, AgentKind::ClaudeCode, "sess-a")
            .await
            .unwrap()
    );

    // Control: the same scope + operator + native session renews and resolves
    // to the exact run and workstream.
    let renewed = store
        .writer
        .renew_attached_lease(
            ws,
            proj,
            AgentKind::ClaudeCode,
            "sess-a",
            Some(alice.clone()),
            IDLE,
        )
        .await
        .unwrap()
        .expect("alice renews her own attached lease");
    assert_eq!(renewed.run_id, run.run_id);
    assert_eq!(renewed.workstream_id, run.workstream_id);

    // A foreign operator cannot locate or extend it.
    assert!(
        store
            .writer
            .renew_attached_lease(ws, proj, AgentKind::ClaudeCode, "sess-a", Some(bob), IDLE)
            .await
            .unwrap()
            .is_none(),
        "a foreign operator must not renew another's attach lease"
    );
    // A foreign (workspace, project) cannot either.
    assert!(
        store
            .writer
            .renew_attached_lease(
                ws,
                other_proj,
                AgentKind::ClaudeCode,
                "sess-a",
                Some(alice.clone()),
                IDLE,
            )
            .await
            .unwrap()
            .is_none(),
        "a foreign project must not renew the lease"
    );
    // A different native session id does not match.
    assert!(
        store
            .writer
            .renew_attached_lease(
                ws,
                proj,
                AgentKind::ClaudeCode,
                "sess-b",
                Some(alice.clone()),
                IDLE,
            )
            .await
            .unwrap()
            .is_none()
    );
    // A different agent kind does not match.
    assert!(
        store
            .writer
            .renew_attached_lease(
                ws,
                proj,
                AgentKind::Codex,
                "sess-a",
                Some(alice.clone()),
                IDLE
            )
            .await
            .unwrap()
            .is_none()
    );
    // An anonymous caller does not match an owned run.
    assert!(
        store
            .writer
            .renew_attached_lease(ws, proj, AgentKind::ClaudeCode, "sess-a", None, IDLE)
            .await
            .unwrap()
            .is_none()
    );

    // A released run is terminal: a late event cannot renew it.
    assert!(store.writer.cancel_managed_run(run.run_id).await.unwrap());
    assert!(
        store
            .writer
            .renew_attached_lease(ws, proj, AgentKind::ClaudeCode, "sess-a", Some(alice), IDLE)
            .await
            .unwrap()
            .is_none(),
        "a released attach run is never revived by a late event"
    );
}

#[tokio::test]
async fn poll_attached_session_isolates_owner_checkout_and_reports_supersession() {
    use ai_memory_core::{AttachedSessionState, ManagedRunId};
    use ai_memory_store::{FinishWorkstreamRun, PollAttachedSession};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let other_proj = store
        .writer
        .get_or_create_project(ws, "other-app", None)
        .await
        .unwrap();
    let alice = operator("alice");
    let bob = operator("bob");
    let repo_fp = "a".repeat(64);
    let tree_fp = "b".repeat(64);
    let other_tree_fp = "c".repeat(64);
    const IDLE: i64 = 60 * 1_000_000;

    let run = store
        .writer
        .prepare_workstream_run_owned(
            PrepareWorkstreamRun {
                scope_by_id: false,
                workspace_id: ws,
                project_id: proj,
                repo_fingerprint: repo_fp.clone(),
                worktree_fingerprint: tree_fp.clone(),
                cwd: "/repo/main".into(),
                agent: AgentKind::ClaudeCode,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: WorkstreamSelection::New("attached".into()),
                lease_owner: "hook-attach:sessa".into(),
            },
            Some(alice.clone()),
        )
        .await
        .unwrap();
    assert!(
        store
            .writer
            .link_managed_run_session(run.run_id, AgentKind::ClaudeCode, "sess-a")
            .await
            .unwrap()
    );
    let read_expiry = |run_id: ManagedRunId| {
        let reader = store.reader.clone();
        async move {
            reader
                .with_conn(move |conn| {
                    Ok(conn.query_row(
                        "SELECT lease_expires_at FROM managed_runs WHERE id = ?1",
                        [run_id.as_bytes()],
                        |row| row.get::<_, i64>(0),
                    )?)
                })
                .await
                .unwrap()
        }
    };

    // Incremental `Stop` (`complete: false`) persists `source_cursor` without
    // changing the lease already renewed by the hook.
    store
        .writer
        .renew_attached_lease(
            ws,
            proj,
            AgentKind::ClaudeCode,
            "sess-a",
            Some(alice.clone()),
            IDLE,
        )
        .await
        .unwrap()
        .unwrap();
    let expiry = read_expiry(run.run_id).await;
    let authority = finish_authority(ai_memory_core::AuthLevel::Root, None, Some("alice"));
    store
        .writer
        .finish_workstream_run(
            authority,
            FinishWorkstreamRun {
                sanitizer: ai_memory_core::Sanitizer::builtin(),
                run_id: run.run_id,
                native_session_id: Some("sess-a".into()),
                source_cursor: Some("cursor-turn-1".into()),
                events: Vec::new(),
                complete: false,
                segment_path: None,
                exit_code: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(read_expiry(run.run_id).await, expiry);

    let make_poll = |project_id, tree: &str, agent, owner: Option<String>| PollAttachedSession {
        workspace_id: ws,
        project_id,
        repo_fingerprint: repo_fp.clone(),
        worktree_fingerprint: tree.to_string(),
        agent,
        native_session_id: "sess-a".into(),
        owner_user: owner,
        lease_micros: IDLE,
    };

    // Control: Alice's own checkout/session returns Active with her persisted cursor.
    let before_poll = jiff::Timestamp::now().as_microsecond();
    let active = store
        .writer
        .poll_attached_session(make_poll(
            proj,
            &tree_fp,
            AgentKind::ClaudeCode,
            Some(alice.clone()),
        ))
        .await
        .unwrap();
    let after_poll = jiff::Timestamp::now().as_microsecond();
    assert_eq!(active.state, AttachedSessionState::Active);
    assert_eq!(active.run_id, Some(run.run_id));
    assert_eq!(active.workstream_id, Some(run.workstream_id));
    assert_eq!(active.workstream_name.as_deref(), Some("attached"));
    assert_eq!(active.source_cursor.as_deref(), Some("cursor-turn-1"));
    assert!(
        (before_poll + IDLE..=after_poll + IDLE).contains(&read_expiry(run.run_id).await),
        "polling must honor the configured 60-second idle lease"
    );

    // Adversarial probes: foreign operator, foreign project, linked worktree
    // fingerprint mismatch, and wrong harness must all return Unattached.
    for probe in [
        make_poll(proj, &tree_fp, AgentKind::ClaudeCode, Some(bob)),
        make_poll(
            other_proj,
            &tree_fp,
            AgentKind::ClaudeCode,
            Some(alice.clone()),
        ),
        make_poll(
            proj,
            &other_tree_fp,
            AgentKind::ClaudeCode,
            Some(alice.clone()),
        ),
        make_poll(proj, &tree_fp, AgentKind::Codex, Some(alice.clone())),
        make_poll(proj, &tree_fp, AgentKind::ClaudeCode, None),
    ] {
        let res = store.writer.poll_attached_session(probe).await.unwrap();
        assert_eq!(res.state, AttachedSessionState::Unattached);
        assert!(res.run_id.is_none());
    }

    // Idle lapse with NO superseding claim: opens a successor run on the same
    // workstream and preserves `source_cursor`.
    assert!(store.writer.cancel_managed_run(run.run_id).await.unwrap());
    let before_resume = jiff::Timestamp::now().as_microsecond();
    let resumed = store
        .writer
        .poll_attached_session(make_poll(
            proj,
            &tree_fp,
            AgentKind::ClaudeCode,
            Some(alice.clone()),
        ))
        .await
        .unwrap();
    let after_resume = jiff::Timestamp::now().as_microsecond();
    assert_eq!(resumed.state, AttachedSessionState::Active);
    let successor_id = resumed.run_id.expect("successor run opened");
    assert_ne!(successor_id, run.run_id);
    assert_eq!(resumed.workstream_id, Some(run.workstream_id));
    assert_eq!(resumed.source_cursor.as_deref(), Some("cursor-turn-1"));
    assert!(
        (before_resume + IDLE..=after_resume + IDLE).contains(&read_expiry(successor_id).await),
        "resumed successor run must honor the configured 60-second idle lease"
    );

    // Store-level clamp check: both `renew_attached_lease` and `poll_attached_session`
    // clamp `lease_micros` into `60_000_000..=86_400_000_000` with `saturating_add`.
    let before_min = jiff::Timestamp::now().as_microsecond();
    store
        .writer
        .renew_attached_lease(
            ws,
            proj,
            AgentKind::ClaudeCode,
            "sess-a",
            Some(alice.clone()),
            0,
        )
        .await
        .unwrap()
        .unwrap();
    let after_min = jiff::Timestamp::now().as_microsecond();
    assert!(
        (before_min + 60_000_000..=after_min + 60_000_000)
            .contains(&read_expiry(successor_id).await),
        "sub-minimum lease_micros must clamp up to 60 seconds"
    );
    let before_max = jiff::Timestamp::now().as_microsecond();
    let mut huge_poll = make_poll(proj, &tree_fp, AgentKind::ClaudeCode, Some(alice.clone()));
    huge_poll.lease_micros = i64::MAX;
    let huge_res = store.writer.poll_attached_session(huge_poll).await.unwrap();
    let after_max = jiff::Timestamp::now().as_microsecond();
    assert_eq!(huge_res.state, AttachedSessionState::Active);
    assert!(
        (before_max + 86_400_000_000..=after_max + 86_400_000_000)
            .contains(&read_expiry(successor_id).await),
        "oversized lease_micros must clamp down to 86400 seconds without overflow"
    );

    // Idle lapse WITH a superseding run (`ai-memory run codex` claimed `attached`):
    // `sess-a` reports `Superseded`, never revives or steals Codex's active lease,
    // and `release_attached_lease` returns `false` so legacy session-end applies.
    assert!(store.writer.cancel_managed_run(successor_id).await.unwrap());
    let codex_run = store
        .writer
        .prepare_workstream_run_owned(
            PrepareWorkstreamRun {
                scope_by_id: false,
                workspace_id: ws,
                project_id: proj,
                repo_fingerprint: repo_fp.clone(),
                worktree_fingerprint: tree_fp.clone(),
                cwd: "/repo/main".into(),
                agent: AgentKind::Codex,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: WorkstreamSelection::Named("attached".into()),
                lease_owner: "launcher:codex".into(),
            },
            Some(alice.clone()),
        )
        .await
        .unwrap();
    let superseded = store
        .writer
        .poll_attached_session(make_poll(
            proj,
            &tree_fp,
            AgentKind::ClaudeCode,
            Some(alice.clone()),
        ))
        .await
        .unwrap();
    assert_eq!(superseded.state, AttachedSessionState::Superseded);
    assert!(superseded.run_id.is_none());
    assert_eq!(superseded.workstream_id, Some(run.workstream_id));
    assert_eq!(superseded.workstream_name.as_deref(), Some("attached"));

    let codex_status = store
        .reader
        .managed_run_status(codex_run.run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        codex_status.state, "active",
        "polling a superseded desktop session must leave the newer Codex lease untouched"
    );
    assert!(
        !store
            .writer
            .release_attached_lease(ws, proj, AgentKind::ClaudeCode, "sess-a", Some(alice))
            .await
            .unwrap(),
        "a superseded session ends unattached"
    );
}

#[tokio::test]
async fn managed_kiro_v3_migration_upgrades_same_uuid_and_refuses_foreign_or_non_kiro() {
    use ai_memory_core::{AuthLevel, NewWorkstreamEvent, Sanitizer, WorkstreamEventKind};
    use ai_memory_store::{
        FinishWorkstreamRun, LinkManagedRunSessionInScope, ManagedRunHookIdentity,
    };

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let other_proj = store
        .writer
        .get_or_create_project(ws, "other-project", None)
        .await
        .unwrap();
    let alice = operator("alice");
    let bob = operator("bob");

    let uuid_a = "486134d2-1111-4222-8333-444455556666";
    let uuid_b = "99999999-1111-4222-8333-444455556666";
    let migrated_a = format!("cli_{uuid_a}_Ij4kx8Rj");
    let migrated_a_next = format!("cli_{uuid_a}_Zx91AbCd");
    let migrated_b = format!("cli_{uuid_b}_Ij4kx8Rj");

    // 1. Seed a finished Kiro v2 run on `<uuid_A>` with 2 events (`delivery_cursor = 2`),
    // followed by a Claude turn adding event #3 (`sync_through = 3`).
    let v2_run = store
        .writer
        .prepare_workstream_run_owned(
            PrepareWorkstreamRun {
                scope_by_id: true,
                workspace_id: ws,
                project_id: proj,
                repo_fingerprint: "kiro-mig-repo".into(),
                worktree_fingerprint: "tree-main".into(),
                cwd: "/repo/main".into(),
                agent: AgentKind::KiroCli,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: WorkstreamSelection::New("kiro-mig".into()),
                lease_owner: "launcher:kiro-v2".into(),
            },
            Some(alice.clone()),
        )
        .await
        .unwrap();
    assert!(
        store
            .writer
            .link_managed_run_session(v2_run.run_id, AgentKind::KiroCli, uuid_a)
            .await
            .unwrap()
    );
    let authority = finish_authority(AuthLevel::Root, None, Some("alice"));
    store
        .writer
        .finish_workstream_run(
            authority.clone(),
            FinishWorkstreamRun {
                sanitizer: Sanitizer::builtin(),
                run_id: v2_run.run_id,
                native_session_id: Some(uuid_a.into()),
                source_cursor: Some("{\"offset\":100}".into()),
                events: vec![
                    NewWorkstreamEvent {
                        event_id: "kiro-v2-e1".into(),
                        agent: AgentKind::KiroCli,
                        native_session_id: uuid_a.into(),
                        source_record_id: Some("r1".into()),
                        kind: WorkstreamEventKind::Message,
                        role: Some("user".into()),
                        content: "v2 prompt".into(),
                        occurred_at: None,
                        metadata: serde_json::json!({}),
                    },
                    NewWorkstreamEvent {
                        event_id: "kiro-v2-e2".into(),
                        agent: AgentKind::KiroCli,
                        native_session_id: uuid_a.into(),
                        source_record_id: Some("r2".into()),
                        kind: WorkstreamEventKind::Message,
                        role: Some("assistant".into()),
                        content: "v2 reply".into(),
                        occurred_at: None,
                        metadata: serde_json::json!({}),
                    },
                ],
                complete: true,
                segment_path: None,
                exit_code: Some(0),
            },
        )
        .await
        .unwrap();

    let claude_run = store
        .writer
        .prepare_workstream_run_owned(
            PrepareWorkstreamRun {
                scope_by_id: true,
                workspace_id: ws,
                project_id: proj,
                repo_fingerprint: "kiro-mig-repo".into(),
                worktree_fingerprint: "tree-main".into(),
                cwd: "/repo/main".into(),
                agent: AgentKind::ClaudeCode,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: WorkstreamSelection::Named("kiro-mig".into()),
                lease_owner: "launcher:claude".into(),
            },
            Some(alice.clone()),
        )
        .await
        .unwrap();
    store
        .writer
        .accept_managed_run_context(claude_run.run_id)
        .await
        .unwrap();
    store
        .writer
        .finish_workstream_run(
            authority.clone(),
            FinishWorkstreamRun {
                sanitizer: Sanitizer::builtin(),
                run_id: claude_run.run_id,
                native_session_id: Some("claude-sess-1".into()),
                source_cursor: None,
                events: vec![NewWorkstreamEvent {
                    event_id: "claude-e3".into(),
                    agent: AgentKind::ClaudeCode,
                    native_session_id: "claude-sess-1".into(),
                    source_record_id: Some("c1".into()),
                    kind: WorkstreamEventKind::Message,
                    role: Some("assistant".into()),
                    content: "claude delta only".into(),
                    occurred_at: None,
                    metadata: serde_json::json!({}),
                }],
                complete: true,
                segment_path: None,
                exit_code: Some(0),
            },
        )
        .await
        .unwrap();

    // 2. Prepare the Kiro resume run and pre-link `<uuid_A>` (simulating a launch
    // before Kiro v3 creates `cli_<uuid_A>_Ij4kx8Rj`).
    let run = store
        .writer
        .prepare_workstream_run_owned(
            PrepareWorkstreamRun {
                scope_by_id: true,
                workspace_id: ws,
                project_id: proj,
                repo_fingerprint: "kiro-mig-repo".into(),
                worktree_fingerprint: "tree-main".into(),
                cwd: "/repo/main".into(),
                agent: AgentKind::KiroCli,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: WorkstreamSelection::Named("kiro-mig".into()),
                lease_owner: "launcher:kiro-v3".into(),
            },
            Some(alice.clone()),
        )
        .await
        .unwrap();
    assert_eq!(run.native_session_id.as_deref(), Some(uuid_a));
    assert_eq!(run.sync_after, 2);
    assert_eq!(run.sync_through, 3);
    assert!(
        store
            .writer
            .link_managed_run_session(run.run_id, AgentKind::KiroCli, uuid_a)
            .await
            .unwrap()
    );

    // 3. Adversarial checks BEFORE legitimate upgrade:
    // (a) Different UUID `cli_<uuid_B>_...` is refused by both `pinned_hook_scope` and linking.
    for bad_id in [
        migrated_b.as_str(),
        "cli_486134d2-1111-4222-8333-444455556666_bad..suf",
        "cli_486134d2-1111-4222-8333-444455556666_bad_suf",
        "sess_486134d2-1111-4222-8333-444455556666",
    ] {
        let err = store
            .reader
            .managed_run_pinned_scope(ManagedRunHookIdentity {
                run_id: run.run_id,
                agent: AgentKind::KiroCli,
                cwd: Some("/repo/main".into()),
                resolved_cwd: None,
                native_session_id: bad_id.into(),
                owner_user: Some(alice.clone()),
                session_start: true,
                session_boundary: ManagedSessionBoundary::Other,
            })
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::ManagedRunBoundaryRefused),
            "must refuse {bad_id}: {err:?}"
        );
        assert_eq!(
            store
                .writer
                .link_managed_run_session_in_scope(LinkManagedRunSessionInScope {
                    run_id: run.run_id,
                    workspace_id: ws,
                    project_id: proj,
                    agent: AgentKind::KiroCli,
                    native_session_id: bad_id.into(),
                    owner_user: Some(alice.clone()),
                })
                .await
                .unwrap(),
            ManagedRunSessionLink::NoMatch,
            "link must refuse {bad_id}"
        );
    }

    // (b) Non-Kiro agent with `<uuid_A>` -> `cli_<uuid_A>_...` shape is refused!
    let gemini_run = store
        .writer
        .prepare_workstream_run_owned(
            PrepareWorkstreamRun {
                scope_by_id: true,
                workspace_id: ws,
                project_id: proj,
                repo_fingerprint: "kiro-mig-repo".into(),
                worktree_fingerprint: "tree-gemini".into(),
                cwd: "/repo/gemini".into(),
                agent: AgentKind::GeminiCli,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: WorkstreamSelection::New("gemini-no-mig".into()),
                lease_owner: "launcher:gemini".into(),
            },
            Some(alice.clone()),
        )
        .await
        .unwrap();
    assert!(
        store
            .writer
            .link_managed_run_session(gemini_run.run_id, AgentKind::GeminiCli, uuid_a)
            .await
            .unwrap()
    );
    assert!(matches!(
        store
            .reader
            .managed_run_pinned_scope(ManagedRunHookIdentity {
                run_id: gemini_run.run_id,
                agent: AgentKind::GeminiCli,
                cwd: Some("/repo/gemini".into()),
                resolved_cwd: None,
                native_session_id: migrated_a.clone(),
                owner_user: Some(alice.clone()),
                session_start: false,
                session_boundary: ManagedSessionBoundary::Other,
            })
            .await,
        Err(StoreError::ManagedRunBoundaryRefused)
    ));
    assert_eq!(
        store
            .writer
            .link_managed_run_session_in_scope(LinkManagedRunSessionInScope {
                run_id: gemini_run.run_id,
                workspace_id: ws,
                project_id: proj,
                agent: AgentKind::GeminiCli,
                native_session_id: migrated_a.clone(),
                owner_user: Some(alice.clone()),
            })
            .await
            .unwrap(),
        ManagedRunSessionLink::NoMatch
    );

    // (c) Cross-project, cross-operator, and other-active-run `cli_<uuid_A>_...` are refused!
    let foreign_proj_id = format!("cli_{uuid_a}_ProjFour");
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: SessionId::from_native(&foreign_proj_id),
            workspace_id: ws,
            project_id: other_proj,
            agent_kind: AgentKind::KiroCli,
            cwd: Some("/repo/other".into()),
            actor_user: Some(alice.clone()),
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .writer
            .link_managed_run_session_in_scope(LinkManagedRunSessionInScope {
                run_id: run.run_id,
                workspace_id: ws,
                project_id: proj,
                agent: AgentKind::KiroCli,
                native_session_id: foreign_proj_id,
                owner_user: Some(alice.clone()),
            })
            .await
            .unwrap(),
        ManagedRunSessionLink::NoMatch,
        "must refuse migrated id already captured in another project"
    );

    let foreign_owner_id = format!("cli_{uuid_a}_BobOwner");
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: SessionId::from_native(&foreign_owner_id),
            workspace_id: ws,
            project_id: proj,
            agent_kind: AgentKind::KiroCli,
            cwd: Some("/repo/main".into()),
            actor_user: Some(bob.clone()),
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .writer
            .link_managed_run_session_in_scope(LinkManagedRunSessionInScope {
                run_id: run.run_id,
                workspace_id: ws,
                project_id: proj,
                agent: AgentKind::KiroCli,
                native_session_id: foreign_owner_id,
                owner_user: Some(alice.clone()),
            })
            .await
            .unwrap(),
        ManagedRunSessionLink::NoMatch,
        "must refuse migrated id captured by another operator"
    );

    let held_active_id = format!("cli_{uuid_a}_HeldLive");
    let parallel_kiro = store
        .writer
        .prepare_workstream_run_owned(
            PrepareWorkstreamRun {
                scope_by_id: true,
                workspace_id: ws,
                project_id: proj,
                repo_fingerprint: "kiro-mig-repo".into(),
                worktree_fingerprint: "tree-parallel".into(),
                cwd: "/repo/parallel".into(),
                agent: AgentKind::KiroCli,
                automatic_harness: false,
                available_agents: Vec::new(),
                selection: WorkstreamSelection::New("kiro-parallel".into()),
                lease_owner: "launcher:parallel".into(),
            },
            Some(alice.clone()),
        )
        .await
        .unwrap();
    assert!(
        store
            .writer
            .link_managed_run_session(parallel_kiro.run_id, AgentKind::KiroCli, &held_active_id)
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .writer
            .link_managed_run_session_in_scope(LinkManagedRunSessionInScope {
                run_id: run.run_id,
                workspace_id: ws,
                project_id: proj,
                agent: AgentKind::KiroCli,
                native_session_id: held_active_id,
                owner_user: Some(alice.clone()),
            })
            .await
            .unwrap(),
        ManagedRunSessionLink::NoMatch,
        "must refuse migrated id currently held by another active run"
    );

    // 4. Legitimate `<uuid_A>` -> `cli_<uuid_A>_Ij4kx8Rj` upgrade succeeds, updates
    // `managed_runs.native_session_id`, and preserves `delivery_cursor = 2` so only
    // event #3 (`claude delta only`) is delivered!
    assert_eq!(
        store
            .reader
            .managed_run_pinned_scope(ManagedRunHookIdentity {
                run_id: run.run_id,
                agent: AgentKind::KiroCli,
                cwd: Some("/repo/main".into()),
                resolved_cwd: None,
                native_session_id: migrated_a.clone(),
                owner_user: Some(alice.clone()),
                session_start: true,
                session_boundary: ManagedSessionBoundary::Other,
            })
            .await
            .unwrap(),
        Some((ws, proj))
    );
    assert_eq!(
        store
            .writer
            .link_managed_run_session_in_scope(LinkManagedRunSessionInScope {
                run_id: run.run_id,
                workspace_id: ws,
                project_id: proj,
                agent: AgentKind::KiroCli,
                native_session_id: migrated_a.clone(),
                owner_user: Some(alice.clone()),
            })
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(run.run_id)
    );
    let status = store
        .reader
        .managed_run_status(run.run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        status.native_session_id.as_deref(),
        Some(migrated_a.as_str())
    );

    let packet = store
        .reader
        .managed_run_context(run.run_id, 64)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(packet.sync_after, 2, "must carry prior v2 delivery_cursor");
    assert_eq!(packet.sync_through, 3);
    assert_eq!(
        packet.events.len(),
        1,
        "v2 events 1..=2 must not be replayed"
    );
    assert_eq!(packet.events[0].content, "claude delta only");

    // Subsequent upgrade from `cli_<uuid_A>_Ij4kx8Rj` -> `cli_<uuid_A>_Zx91AbCd`
    // (same underlying UUID) is also admitted, while downward `<uuid_A>` is refused.
    assert!(
        store
            .writer
            .accept_managed_run_context(run.run_id)
            .await
            .unwrap()
    );
    assert!(matches!(
        store
            .reader
            .managed_run_pinned_scope(ManagedRunHookIdentity {
                run_id: run.run_id,
                agent: AgentKind::KiroCli,
                cwd: Some("/repo/main".into()),
                resolved_cwd: None,
                native_session_id: uuid_a.into(),
                owner_user: Some(alice.clone()),
                session_start: false,
                session_boundary: ManagedSessionBoundary::Other,
            })
            .await,
        Err(StoreError::ManagedRunBoundaryRefused)
    ));
    assert_eq!(
        store
            .writer
            .link_managed_run_session_in_scope(LinkManagedRunSessionInScope {
                run_id: run.run_id,
                workspace_id: ws,
                project_id: proj,
                agent: AgentKind::KiroCli,
                native_session_id: migrated_a_next.clone(),
                owner_user: Some(alice.clone()),
            })
            .await
            .unwrap(),
        ManagedRunSessionLink::Exact(run.run_id)
    );
    let after_second = store
        .reader
        .managed_run_context(run.run_id, 64)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after_second.sync_after, 3,
        "accepted delivery cursor 3 must carry forward across suffix migration"
    );
}

#[tokio::test]
async fn cancel_runs_by_lease_owner_expires_only_matching_active_run_in_scope_and_operator() {
    use ai_memory_core::{AuthLevel, Sanitizer};
    use ai_memory_store::FinishWorkstreamRun;

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let (ws, proj) = scope(&store).await;
    let other_proj = store
        .writer
        .get_or_create_project(ws, "other-project", None)
        .await
        .unwrap();
    let alice = operator("alice");
    let bob = operator("bob");

    let target_lease = "workstation:101:jail-11111111-1111-4111-8111-111111111111";
    let sibling_lease = "workstation:102:jail-22222222-2222-4222-8222-222222222222";
    let finished_lease = "workstation:100:jail-00000000-0000-4000-8000-000000000000";

    let open_run = |project_id, name: &str, lease: &str, owner: String| {
        let store = &store;
        let name = name.to_owned();
        let lease = lease.to_owned();
        async move {
            store
                .writer
                .prepare_workstream_run_owned(
                    PrepareWorkstreamRun {
                        scope_by_id: false,
                        workspace_id: ws,
                        project_id,
                        repo_fingerprint: format!("repo-{name}"),
                        worktree_fingerprint: format!("tree-{name}"),
                        cwd: "/repo".into(),
                        agent: AgentKind::ClaudeCode,
                        automatic_harness: false,
                        available_agents: Vec::new(),
                        selection: WorkstreamSelection::New(name),
                        lease_owner: lease,
                    },
                    Some(owner),
                )
                .await
                .unwrap()
        }
    };

    // Cleanly finished run with `finished_lease`.
    let finished_run = open_run(proj, "ws-finished", finished_lease, alice.clone()).await;
    store
        .writer
        .finish_workstream_run(
            finish_authority(AuthLevel::Root, None, Some("alice")),
            FinishWorkstreamRun {
                sanitizer: Sanitizer::builtin(),
                run_id: finished_run.run_id,
                native_session_id: None,
                source_cursor: None,
                events: Vec::new(),
                complete: true,
                segment_path: None,
                exit_code: Some(0),
            },
        )
        .await
        .unwrap();

    // Target active run, sibling concurrent jail run, foreign-operator run with
    // the SAME `target_lease`, foreign-project run with the SAME `target_lease`,
    // and a hook-attached run.
    let target_run = open_run(proj, "ws-target", target_lease, alice.clone()).await;
    let sibling_run = open_run(proj, "ws-sibling", sibling_lease, alice.clone()).await;
    let foreign_owner_run = open_run(proj, "ws-bob", target_lease, bob.clone()).await;
    let foreign_proj_run = open_run(other_proj, "ws-other-proj", target_lease, alice.clone()).await;
    let attach_run = open_run(proj, "ws-attach", "hook-attach:claude-1", alice.clone()).await;

    // Reserved `hook-attach:*`, empty, and control-char values are rejected.
    for invalid in [
        "",
        "   ",
        "bad\nlease",
        "hook-attach",
        "hook-attach:claude-1",
        "HOOK-ATTACH:claude-1",
    ] {
        assert!(matches!(
            store
                .writer
                .cancel_managed_runs_by_lease_owner(None, ws, proj, Some(alice.clone()), invalid)
                .await,
            Err(StoreError::InvalidState(_))
        ));
    }

    // Cancelling `finished_lease` touches 0 rows and keeps `finished_run` as `finished`.
    assert_eq!(
        store
            .writer
            .cancel_managed_runs_by_lease_owner(None, ws, proj, Some(alice.clone()), finished_lease)
            .await
            .unwrap(),
        0
    );

    // Cancelling `target_lease` as Alice in `(ws, proj)` expires ONLY `target_run`.
    assert_eq!(
        store
            .writer
            .cancel_managed_runs_by_lease_owner(None, ws, proj, Some(alice.clone()), target_lease)
            .await
            .unwrap(),
        1
    );

    let state_of = |run_id| {
        let store = &store;
        async move {
            store
                .reader
                .managed_run_status(run_id)
                .await
                .unwrap()
                .unwrap()
                .state
        }
    };
    assert_eq!(state_of(target_run.run_id).await, "expired");
    assert_eq!(state_of(finished_run.run_id).await, "finished");
    assert_eq!(state_of(sibling_run.run_id).await, "active");
    assert_eq!(state_of(foreign_owner_run.run_id).await, "active");
    assert_eq!(state_of(foreign_proj_run.run_id).await, "active");
    assert_eq!(state_of(attach_run.run_id).await, "active");
}

/// A native session finds the launch scope of its own live managed run and of
/// nothing else (#2620). Each refused row differs from the control in one
/// column, so each names the guard that refuses it.
#[tokio::test]
async fn a_native_session_finds_only_its_own_live_managed_launch() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store.writer.get_or_create_workspace("acme").await.unwrap();
    let api = store
        .writer
        .get_or_create_project(ws, "api", None)
        .await
        .unwrap();
    let web = store
        .writer
        .get_or_create_project(ws, "web", None)
        .await
        .unwrap();
    let alice = operator("alice");
    let launch = |project, tree: &'static str, native: &'static str| {
        let (store, alice) = (&store, alice.clone());
        async move {
            let run = store
                .writer
                .prepare_workstream_run_owned(
                    PrepareWorkstreamRun {
                        scope_by_id: false,
                        workspace_id: ws,
                        project_id: project,
                        repo_fingerprint: "repo".into(),
                        worktree_fingerprint: tree.into(),
                        cwd: "/work/api".into(),
                        agent: AgentKind::Codex,
                        automatic_harness: false,
                        available_agents: Vec::new(),
                        selection: WorkstreamSelection::Current,
                        lease_owner: "host:1".into(),
                    },
                    Some(alice),
                )
                .await
                .unwrap()
                .run_id;
            assert!(
                store
                    .writer
                    .link_managed_run_session(run, AgentKind::Codex, native)
                    .await
                    .unwrap()
            );
            run
        }
    };
    let found = |native: &'static str, owner: Option<String>| {
        let store = &store;
        async move {
            store
                .reader
                .managed_launch_scope(native.into(), owner)
                .await
                .unwrap()
                .map(|scope| scope.project_id)
        }
    };
    let run = launch(api, "tree-a", "thread-a").await;
    let scope = store
        .reader
        .managed_launch_scope("thread-a".into(), Some(alice.clone()))
        .await
        .unwrap()
        .expect("the live run binds its own session");
    assert_eq!(
        (scope.workspace.as_str(), scope.project.as_str()),
        ("acme", "api")
    );
    assert!(scope.covers("/work/api/src") && !scope.covers("/work/api-v2"));

    assert_eq!(found("thread-a", Some(operator("bob"))).await, None);
    assert_eq!(found("thread-a", None).await, None);
    assert_eq!(found("thread-b", Some(alice.clone())).await, None);

    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    for (label, change, undo) in [
        (
            "lapsed lease",
            "lease_expires_at = 1",
            "lease_expires_at = 9000000000000000",
        ),
        (
            "attached by the hooks",
            "lease_owner = 'hook-attach:x'",
            "lease_owner = 'host:1'",
        ),
        (
            "never linked",
            "native_session_linked_at = NULL",
            "native_session_linked_at = 1",
        ),
    ] {
        let set = |columns: &str| {
            conn.execute(
                &format!("UPDATE managed_runs SET {columns} WHERE id = ?1"),
                [run.as_bytes()],
            )
            .unwrap();
        };
        set(change);
        assert_eq!(
            found("thread-a", Some(alice.clone())).await,
            None,
            "{label}"
        );
        set(undo);
        assert_eq!(
            found("thread-a", Some(alice.clone())).await,
            Some(api),
            "{label}: control"
        );
    }

    // Two live runs of different projects claiming one session: no guess.
    let rival = launch(web, "tree-b", "thread-a").await;
    assert_eq!(found("thread-a", Some(alice.clone())).await, None);
    store.writer.cancel_managed_run(rival).await.unwrap();
    assert_eq!(found("thread-a", Some(alice.clone())).await, Some(api));

    // Capture records the session in another project (`run --project NAME`):
    // recall must not split from it, unless the run pins capture by id.
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: SessionId::from_native("thread-a"),
            workspace_id: ws,
            project_id: web,
            agent_kind: AgentKind::Codex,
            cwd: None,
            actor_user: Some(alice.clone()),
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    assert_eq!(found("thread-a", Some(alice.clone())).await, None);
    conn.execute(
        "UPDATE managed_runs SET scope_by_id = 1 WHERE id = ?1",
        [run.as_bytes()],
    )
    .unwrap();
    assert_eq!(found("thread-a", Some(alice.clone())).await, Some(api));

    // A finished run stays finished even if its lease reads as live.
    store.writer.cancel_managed_run(run).await.unwrap();
    conn.execute(
        "UPDATE managed_runs SET lease_expires_at = 9000000000000000 WHERE id = ?1",
        [run.as_bytes()],
    )
    .unwrap();
    assert_eq!(found("thread-a", Some(alice)).await, None);
}

/// Seal a handoff or message as the writer requires, with the built-in rules.
fn sanitized<T: ai_memory_core::Scrub>(value: T) -> ai_memory_core::Sanitized<T> {
    ai_memory_core::Sanitized::new(value, &ai_memory_core::Sanitizer::builtin())
}
