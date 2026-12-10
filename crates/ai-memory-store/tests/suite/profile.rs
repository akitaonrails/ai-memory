//! The cross-project profile's store side
//! (`docs/design-cross-project-profile.md`): where each share mode lives, the
//! reserved-name rules, the per-project `[profile]` flags, and the digest
//! reads. The isolation half is adversarial: a private profile must
//! refuse every other operator, and a shared one must refuse writes from a
//! database user without a grant.

use ai_memory_core::profile::{EffectiveProfileShare, user_profile_project};
use ai_memory_core::{
    AgentKind, NewObservation, NewPage, NewSession, NewUser, ObservationKind, PagePath, ProjectId,
    Sanitized, Sanitizer, SessionId, Tier, UserId, UserRole, WorkspaceId,
};
use ai_memory_store::{
    AccessMode, GrantLevel, ProjectAccess, ProjectPrincipal, ProjectProfileFlags,
    ScopeResolutionError, Store, create_profile_scope, lookup_existing_scope_guarded,
    lookup_profile_scope,
};

async fn user(store: &Store, name: &str) -> UserId {
    store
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
        .unwrap()
}

async fn default_workspace(store: &Store) -> WorkspaceId {
    store
        .writer
        .get_or_create_workspace("default".to_owned())
        .await
        .unwrap()
}

fn profile_page(ws: WorkspaceId, proj: ProjectId, path: &str, body: &str) -> NewPage {
    NewPage {
        workspace_id: ws,
        project_id: proj,
        path: PagePath::new(path).unwrap(),
        title: path.into(),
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

async fn access_mode_of(store: &Store, name: &str) -> (String, Option<Vec<u8>>) {
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.query_row(
        "SELECT access_mode, created_by FROM projects WHERE name = ?1",
        [name],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

/// A private profile is created restricted with its operator as creator,
/// whatever `new_projects_restricted` says; a workspace profile is created
/// open even on a server that restricts new projects.
#[tokio::test]
async fn reserved_profile_projects_get_their_fixed_access_modes() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let alice = user(&store, "alice").await;
    let ws = default_workspace(&store).await;

    let private = create_profile_scope(
        &store.reader,
        &store.writer,
        EffectiveProfileShare::User,
        ws,
        Some(alice),
    )
    .await
    .unwrap();
    let (mode, creator) = access_mode_of(&store, &user_profile_project(alice)).await;
    assert_eq!(mode, "restricted");
    assert_eq!(creator.as_deref(), Some(alice.as_bytes().as_slice()));
    assert_eq!(private.workspace_id, ws);

    store
        .writer
        .set_new_project_mode(AccessMode::Restricted)
        .await
        .unwrap();
    create_profile_scope(
        &store.reader,
        &store.writer,
        EffectiveProfileShare::Workspace,
        ws,
        None,
    )
    .await
    .unwrap();
    assert_eq!(access_mode_of(&store, "_profile").await.0, "open");
}

/// Adversarial: another operator can neither find nor open my private
/// profile. Their own lookup resolves to their own (absent) profile, and
/// naming mine explicitly is refused; my lookup reads it back (control).
#[tokio::test]
async fn a_private_profile_refuses_every_other_operator() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let alice = user(&store, "alice").await;
    let bob = user(&store, "bob").await;
    let ws = default_workspace(&store).await;
    let mine = create_profile_scope(
        &store.reader,
        &store.writer,
        EffectiveProfileShare::User,
        ws,
        Some(alice),
    )
    .await
    .unwrap();

    let found = lookup_profile_scope(&store.reader, EffectiveProfileShare::User, ws, Some(alice))
        .await
        .unwrap();
    assert_eq!(found, Some(mine), "the owner reads her profile back");
    let theirs = lookup_profile_scope(&store.reader, EffectiveProfileShare::User, ws, Some(bob))
        .await
        .unwrap();
    assert_eq!(theirs, None, "bob's own profile does not exist yet");

    for need in [ProjectAccess::Read, ProjectAccess::Write] {
        let err = lookup_existing_scope_guarded(
            &store.reader,
            "default",
            &user_profile_project(alice),
            Some(bob),
            need,
        )
        .await
        .expect_err("bob must not open alice's profile by name");
        assert!(
            matches!(err, ScopeResolutionError::Forbidden(_)),
            "{need:?}: {err}"
        );
    }

    // A private profile with no database user behind the request: nothing to
    // read, and a write is refused rather than landing in a shared place.
    assert_eq!(
        lookup_profile_scope(&store.reader, EffectiveProfileShare::User, ws, None)
            .await
            .unwrap(),
        None
    );
    let err = create_profile_scope(
        &store.reader,
        &store.writer,
        EffectiveProfileShare::User,
        ws,
        None,
    )
    .await
    .expect_err("no database user, no private profile");
    assert!(matches!(err, ScopeResolutionError::Forbidden(_)), "{err}");
}

/// Adversarial: the shared scopes are unioned into everybody's reads, so on a
/// server with database users a write needs root or a write grant on them,
/// for a workspace profile exactly as for `_global`. Reads stay open.
#[tokio::test]
async fn shared_profiles_are_write_gated_for_database_users() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let bob = user(&store, "bob").await;
    let ws = default_workspace(&store).await;

    for share in [
        EffectiveProfileShare::Workspace,
        EffectiveProfileShare::Global,
    ] {
        let err = create_profile_scope(&store.reader, &store.writer, share, ws, Some(bob))
            .await
            .expect_err("bob holds no grant on the shared profile");
        assert!(
            matches!(err, ScopeResolutionError::Forbidden(_)),
            "{share:?}: {err}"
        );
    }

    // Root (no viewer) creates and writes the workspace profile.
    let shared = create_profile_scope(
        &store.reader,
        &store.writer,
        EffectiveProfileShare::Workspace,
        ws,
        None,
    )
    .await
    .unwrap();
    // Reads are open to every user.
    let read = store
        .reader
        .authorize_project(
            shared.workspace_id,
            shared.project_id,
            ProjectPrincipal::user(bob),
            true,
            ProjectAccess::Read,
        )
        .await
        .unwrap();
    assert!(read.is_ok(), "the workspace profile is read-open");

    store
        .writer
        .grant_memory(bob, shared.project_id, GrantLevel::Write, None)
        .await
        .unwrap();
    create_profile_scope(
        &store.reader,
        &store.writer,
        EffectiveProfileShare::Workspace,
        ws,
        Some(bob),
    )
    .await
    .expect("a write grant on _profile admits the write");
}

/// The hollow-project sweep never deletes an empty profile project.
#[tokio::test]
async fn the_hollow_project_sweep_keeps_empty_profile_projects() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = default_workspace(&store).await;
    for name in ["_profile", "_profile.0123456789abcdef", "hollow"] {
        store
            .writer
            .get_or_create_project(ws, name.to_owned(), None)
            .await
            .unwrap();
    }
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute("UPDATE projects SET created_at = 0", [])
        .unwrap();
    let swept = store.writer.sweep_hollow_projects(0).await.unwrap();
    assert!(swept.contains(&"hollow".to_owned()), "{swept:?}");
    assert!(
        !swept.iter().any(|name| name.starts_with("_profile")),
        "{swept:?}"
    );
}

/// The `[profile]` flags default on, persist, and are listed when a project
/// opts out of contributing.
#[tokio::test]
async fn project_profile_flags_persist_and_list_opt_outs() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = default_workspace(&store).await;
    let proj = store
        .writer
        .get_or_create_project(ws, "client-work".to_owned(), None)
        .await
        .unwrap();
    assert_eq!(
        store.reader.project_profile_flags(ws, proj).await.unwrap(),
        ProjectProfileFlags::default()
    );
    let off = ProjectProfileFlags {
        contribute: false,
        consume: false,
    };
    store
        .writer
        .set_project_profile_flags(proj, off)
        .await
        .unwrap();
    assert_eq!(
        store.reader.project_profile_flags(ws, proj).await.unwrap(),
        off
    );
    let opt_outs = store.reader.profile_contribute_opt_outs().await.unwrap();
    assert_eq!(opt_outs.len(), 1);
    assert_eq!(opt_outs[0].project, "client-work");

    store
        .writer
        .set_project_profile_flags(proj, ProjectProfileFlags::default())
        .await
        .unwrap();
    assert!(
        store
            .reader
            .profile_contribute_opt_outs()
            .await
            .unwrap()
            .is_empty()
    );
}

/// Digest inputs: only current, unexpired `profile/` pages, the stack the
/// project's activity shows, and whether the project is new.
#[tokio::test]
async fn digest_inputs_read_entries_stack_and_newness() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = default_workspace(&store).await;
    let global = ai_memory_store::create_global_scope(&store.writer)
        .await
        .unwrap();
    let app = store
        .writer
        .get_or_create_project(ws, "app".to_owned(), None)
        .await
        .unwrap();
    for (path, body) in [
        ("profile/tools/pnpm.md", "# Pnpm\n\nUse pnpm, not npm."),
        ("profile/stack/rust.md", "# Rust\n\nAsync code uses tokio."),
        ("notes/unrelated.md", "# Note\n\nnot a profile entry"),
    ] {
        store
            .writer
            .upsert_page(profile_page(
                global.workspace_id,
                global.project_id,
                path,
                body,
            ))
            .await
            .unwrap();
    }
    let mut expired = profile_page(
        global.workspace_id,
        global.project_id,
        "profile/habits/old.md",
        "# Old\n\nexpired habit",
    );
    expired.expires_at = Some(jiff::Timestamp::from_second(1).unwrap());
    store.writer.upsert_page(expired).await.unwrap();

    let inputs = store
        .reader
        .profile_digest_inputs(global.as_tuple(), (ws, app))
        .await
        .unwrap();
    let paths: Vec<&str> = inputs.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["profile/stack/rust.md", "profile/tools/pnpm.md"]
    );
    assert!(inputs.project_tags.is_empty());
    assert!(!inputs.project_has_pages, "a project without pages is new");

    let session = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: session,
            workspace_id: ws,
            project_id: app,
            agent_kind: AgentKind::ClaudeCode,
            cwd: Some("/repo/app".into()),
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
                session_id: session,
                workspace_id: ws,
                project_id: app,
                kind: ObservationKind::PostToolUse,
                extension: None,
                source_event: None,
                title: "Edit crates/core/Cargo.toml".into(),
                body: String::new(),
                importance: 5,
                occurred_at: None,
                file_path: None,
                trust_class: None,
            },
            &Sanitizer::builtin(),
        ))
        .await
        .unwrap();
    store
        .writer
        .upsert_page(profile_page(ws, app, "notes/first.md", "# First\n\nhello"))
        .await
        .unwrap();
    let inputs = store
        .reader
        .profile_digest_inputs(global.as_tuple(), (ws, app))
        .await
        .unwrap();
    assert!(
        inputs.project_tags.contains("rust"),
        "{:?}",
        inputs.project_tags
    );
    assert!(inputs.project_has_pages);
}

/// The hook-ingest path (the only writer of a non-NULL origin) stamps it both
/// when it creates the session row and when the row already exists (a
/// handoff-accept or any prior event beat the first automation-tagged capture).
/// `harvest_prompts = "interactive"` then skips both automation sessions'
/// prompts while an ordinary origin-less session still contributes; the default
/// keeps everything (#2180).
#[tokio::test]
async fn hook_ingest_stamps_origin_on_create_and_on_an_existing_row() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = default_workspace(&store).await;
    let app = store
        .writer
        .get_or_create_project(ws, "app".to_owned(), None)
        .await
        .unwrap();

    // An ordinary interactive session: `begin_session` leaves origin NULL, so it
    // is never filtered. Its prompt is the control the filter must keep.
    let interactive = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: interactive,
            workspace_id: ws,
            project_id: app,
            agent_kind: AgentKind::ClaudeCode,
            cwd: Some("/repo/app".into()),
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
                session_id: interactive,
                workspace_id: ws,
                project_id: app,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: String::new(),
                body: "use pnpm here".to_owned(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
            &Sanitizer::builtin(),
        ))
        .await
        .unwrap();

    // Session A: the automation capture event creates the row itself.
    let created_by_capture = SessionId::new();
    // Session B: an origin-less row exists first (e.g. handoff accept), then the
    // automation capture event arrives and must stamp it.
    let pre_existing = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: pre_existing,
            workspace_id: ws,
            project_id: app,
            agent_kind: AgentKind::ClaudeCode,
            cwd: Some("/repo/app".into()),
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();

    for (session, body) in [
        (created_by_capture, "created by the automation capture"),
        (pre_existing, "stamped onto the existing row"),
    ] {
        let new_session = NewSession {
            occurred_at: None,
            id: session,
            workspace_id: ws,
            project_id: app,
            agent_kind: AgentKind::ClaudeCode,
            cwd: Some("/repo/app".into()),
            actor_user: None,
            origin: Some(ai_memory_core::SessionOrigin::Automation),
            lineage: None,
        };
        let obs = NewObservation {
            occurred_at: None,
            session_id: session,
            workspace_id: ws,
            project_id: app,
            kind: ObservationKind::UserPrompt,
            extension: None,
            source_event: None,
            title: String::new(),
            body: body.to_owned(),
            importance: 5,
            file_path: None,
            trust_class: None,
        };
        store
            .writer
            .admit_hook_session_event(
                new_session,
                Sanitized::new(obs, &Sanitizer::builtin()),
                ai_memory_core::OwnerFilter::Any,
                None,
                None,
            )
            .await
            .unwrap();
    }

    let mark = ai_memory_store::ProfileHarvestMark::default();
    // With the policy off every prompt is read (control).
    let (all, _, _) = store
        .reader
        .profile_harvest_inputs(ws, app, mark, 50, false)
        .await
        .unwrap();
    assert_eq!(all.len(), 3, "all three prompts present without the filter");
    // With the policy on, both automation sessions are filtered (the one the
    // capture created and the one whose row already existed), and only the
    // interactive session's prompt remains.
    let (kept, _, _) = store
        .reader
        .profile_harvest_inputs(ws, app, mark, 50, true)
        .await
        .unwrap();
    let bodies: Vec<&str> = kept.iter().map(|p| p.body.as_str()).collect();
    assert_eq!(bodies, vec!["use pnpm here"], "only the interactive prompt");
    assert!(
        kept.iter().all(|p| p.session_id == interactive),
        "both automation sessions must be filtered out"
    );
}

/// Newness honours the TTL, both directions. A project whose every page has
/// passed its `expires_at` is as new as one that never had a page: its pages
/// are already hidden from every other digest read, so counting them would
/// halve the digest budget and suppress the `profile apply` offer for a
/// project with nothing left to show. A single live page still counts.
#[tokio::test]
async fn expired_pages_do_not_make_a_project_look_established() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = default_workspace(&store).await;
    let global = ai_memory_store::create_global_scope(&store.writer)
        .await
        .unwrap();
    let app = store
        .writer
        .get_or_create_project(ws, "app".to_owned(), None)
        .await
        .unwrap();

    let mut expired = profile_page(ws, app, "notes/stale.md", "# Stale\n\nlong gone");
    expired.expires_at = Some(jiff::Timestamp::from_second(1).unwrap());
    store.writer.upsert_page(expired).await.unwrap();

    let inputs = store
        .reader
        .profile_digest_inputs(global.as_tuple(), (ws, app))
        .await
        .unwrap();
    assert!(
        !inputs.project_has_pages,
        "a project whose every page has expired is still new"
    );

    store
        .writer
        .upsert_page(profile_page(
            ws,
            app,
            "notes/live.md",
            "# Live\n\nstill here",
        ))
        .await
        .unwrap();
    let inputs = store
        .reader
        .profile_digest_inputs(global.as_tuple(), (ws, app))
        .await
        .unwrap();
    assert!(
        inputs.project_has_pages,
        "one unexpired page means the project has memory"
    );
}

/// Harvest, list, status and the digest used to stop at 200 pages in path
/// order. A later category then vanished from those views, and the harvester
/// treated its ledger rows as removed by the user. Every read keeps the page
/// after that old cap.
#[tokio::test]
async fn profile_reads_keep_pages_past_the_old_two_hundred_path_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let global = ai_memory_store::create_global_scope(&store.writer)
        .await
        .unwrap();

    for i in 0..200 {
        let path = format!("profile/habits/h{i:03}.md");
        store
            .writer
            .upsert_page(profile_page(
                global.workspace_id,
                global.project_id,
                &path,
                "Always keep pull requests small.",
            ))
            .await
            .unwrap();
    }
    store
        .writer
        .upsert_page(profile_page(
            global.workspace_id,
            global.project_id,
            "profile/workflow/ship.md",
            "Ship a patch as soon as it is ready.",
        ))
        .await
        .unwrap();

    let (pages, _) = store
        .reader
        .profile_scope_pages(global.workspace_id, global.project_id)
        .await
        .unwrap();
    assert_eq!(pages.len(), 201);
    assert!(
        pages
            .iter()
            .any(|page| page.path == "profile/workflow/ship.md"),
        "harvester read dropped the page after the old path cap"
    );

    let all = store
        .reader
        .profile_entries(global.workspace_id, global.project_id)
        .await
        .unwrap();
    assert_eq!(all.len(), 201);
    assert!(
        all.iter()
            .any(|entry| entry.path == "profile/workflow/ship.md")
    );

    let inputs = store
        .reader
        .profile_digest_inputs(global.as_tuple(), global.as_tuple())
        .await
        .unwrap();
    assert_eq!(inputs.entries.len(), 201);
    assert!(
        inputs
            .entries
            .iter()
            .any(|entry| entry.path == "profile/workflow/ship.md")
    );
}

/// The session-start digest runs on the first prompt of every session, so its
/// read of the profile is bounded even after #1946 lifted the old 200-row cap.
/// The cap sits far above what a digest budget can show, and it never reaches
/// the harvester or the list/status/apply views: those still read every page.
#[tokio::test]
async fn session_start_digest_read_is_bounded_but_scope_reads_are_not() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let global = ai_memory_store::create_global_scope(&store.writer)
        .await
        .unwrap();
    let cap = ai_memory_store::PROFILE_DIGEST_READ_CAP;
    assert!(cap > 200, "the cap must sit well above the old 200-row cap");

    let pages: Vec<NewPage> = (0..=cap)
        .map(|i| {
            profile_page(
                global.workspace_id,
                global.project_id,
                &format!("profile/habits/h{i:05}.md"),
                "Always keep pull requests small.",
            )
        })
        .collect();
    store.writer.upsert_pages_batch(pages).await.unwrap();

    let inputs = store
        .reader
        .profile_digest_inputs(global.as_tuple(), global.as_tuple())
        .await
        .unwrap();
    assert_eq!(
        inputs.entries.len(),
        cap,
        "digest read must stop at the cap"
    );

    let all = store
        .reader
        .profile_entries(global.workspace_id, global.project_id)
        .await
        .unwrap();
    assert_eq!(all.len(), cap + 1, "list/status/apply read the whole scope");
    let (scope_pages, _) = store
        .reader
        .profile_scope_pages(global.workspace_id, global.project_id)
        .await
        .unwrap();
    assert_eq!(
        scope_pages.len(),
        cap + 1,
        "the harvester's convergence read stays uncapped"
    );
}

/// With `harvest_prompts = "interactive"` the batch window is counted over
/// the prompts the filter keeps. A window filled by automation prompts alone
/// returns nothing, so the mark cannot move and every later pass reads the
/// same empty window: the interactive prompts behind it are never harvested.
#[tokio::test]
async fn harvest_reads_past_a_batch_of_automation_prompts() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = default_workspace(&store).await;
    let app = store
        .writer
        .get_or_create_project(ws, "app".to_owned(), None)
        .await
        .unwrap();
    for (origin, at, body) in [
        (
            Some(ai_memory_core::SessionOrigin::Automation),
            2_000_000,
            "Generated orchestrator brief.",
        ),
        (
            Some(ai_memory_core::SessionOrigin::Automation),
            3_000_000,
            "Co-timestamped automation brief.",
        ),
        (None, 3_000_000, "Always use pnpm."),
        (None, 4_000_000, "Prefer explicit imports."),
    ] {
        let session = SessionId::new();
        let new_session = NewSession {
            occurred_at: Some(1_000_000),
            id: session,
            workspace_id: ws,
            project_id: app,
            agent_kind: AgentKind::ClaudeCode,
            cwd: Some("/repo/app".into()),
            actor_user: None,
            origin,
            lineage: None,
        };
        let obs = NewObservation {
            session_id: session,
            workspace_id: ws,
            project_id: app,
            kind: ObservationKind::UserPrompt,
            extension: None,
            source_event: None,
            title: "prompt".into(),
            body: body.into(),
            importance: 5,
            occurred_at: Some(at),
            file_path: None,
            trust_class: None,
        };
        store
            .writer
            .admit_hook_session_event(
                new_session,
                Sanitized::new(obs, &Sanitizer::builtin()),
                ai_memory_core::OwnerFilter::Any,
                None,
                None,
            )
            .await
            .unwrap();
    }

    let mark = ai_memory_store::ProfileHarvestMark::default();
    let (all, _, _) = store
        .reader
        .profile_harvest_inputs(ws, app, mark, 50, false)
        .await
        .unwrap();
    assert_eq!(all.len(), 4, "all prompts are stored");
    let (kept, _, _) = store
        .reader
        .profile_harvest_inputs(ws, app, mark, 1, true)
        .await
        .unwrap();
    let bodies: Vec<&str> = kept.iter().map(|p| p.body.as_str()).collect();
    assert_eq!(
        bodies,
        vec!["Always use pnpm."],
        "earlier and co-timestamped automation prompts must stay excluded while the interactive prompt is kept"
    );
    let (kept_two, _, _) = store
        .reader
        .profile_harvest_inputs(ws, app, mark, 2, true)
        .await
        .unwrap();
    let two_bodies: Vec<&str> = kept_two.iter().map(|p| p.body.as_str()).collect();
    assert_eq!(
        two_bodies,
        vec!["Always use pnpm.", "Prefer explicit imports."],
        "co-timestamped automation prompt must not consume a slot in the harvest cutoff window"
    );
}

/// Imported prompts keep their own `occurred_at`, so several can share one
/// timestamp, and a page batch can share one `updated_at`. A harvest pass
/// that ends inside such a group must still return the rest of it, or the
/// mark moves past the group and the rest is never read.
#[tokio::test]
async fn harvest_reads_every_row_of_a_timestamp_group_split_by_the_batch() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = default_workspace(&store).await;
    let app = store
        .writer
        .get_or_create_project(ws, "app".to_owned(), None)
        .await
        .unwrap();
    let session = SessionId::new();
    store
        .writer
        .begin_session(NewSession {
            occurred_at: Some(1_000_000),
            id: session,
            workspace_id: ws,
            project_id: app,
            agent_kind: AgentKind::ClaudeCode,
            cwd: Some("/repo/app".into()),
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    for body in ["Always use pnpm.", "Never force-push to main."] {
        store
            .writer
            .insert_observation(Sanitized::new(
                NewObservation {
                    session_id: session,
                    workspace_id: ws,
                    project_id: app,
                    kind: ObservationKind::UserPrompt,
                    extension: None,
                    source_event: None,
                    title: "prompt".into(),
                    body: body.into(),
                    importance: 5,
                    occurred_at: Some(2_000_000),
                    file_path: None,
                    trust_class: None,
                },
                &Sanitizer::builtin(),
            ))
            .await
            .unwrap();
    }
    for path in ["decisions/a.md", "decisions/b.md"] {
        store
            .writer
            .upsert_page(profile_page(ws, app, path, "# Decision\n\nUse tokio."))
            .await
            .unwrap();
    }
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute(
        "UPDATE pages SET updated_at = 3000000 WHERE path IN ('decisions/a.md', 'decisions/b.md')",
        [],
    )
    .unwrap();

    let mut mark = ai_memory_store::ProfileHarvestMark::default();
    let (mut prompts, mut pages) = (Vec::new(), Vec::new());
    for _ in 0..4 {
        let (new_prompts, new_pages, _) = store
            .reader
            .profile_harvest_inputs(ws, app, mark, 1, false)
            .await
            .unwrap();
        if new_prompts.is_empty() && new_pages.is_empty() {
            break;
        }
        for prompt in new_prompts {
            mark.observations_until = mark.observations_until.max(prompt.created_at);
            prompts.push(prompt.body);
        }
        for page in new_pages {
            mark.pages_until = mark.pages_until.max(page.updated_at);
            pages.push(page.path);
        }
    }
    prompts.sort();
    pages.sort();
    assert_eq!(
        prompts,
        vec!["Always use pnpm.", "Never force-push to main."],
        "a prompt sharing the batch's last timestamp was never harvested"
    );
    assert_eq!(
        pages,
        vec!["decisions/a.md", "decisions/b.md"],
        "a page sharing the batch's last timestamp was never harvested"
    );
}
