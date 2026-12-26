//! A request's writes re-check its project grant as they run
//! (GHSA-4574-3j4v-5v5f).
//!
//! The up-front check (`authorize_scope_for_caller`) and the write it guards
//! are two writer commands, and a revocation is a writer command too. These
//! tests revoke between the two, the order the writer's FIFO queue would give
//! a revocation that arrives mid-request, and send the write through
//! [`WriterHandle::for_caller`]: it must be refused, and every later command of
//! the same request with it. The controls pin what must not change: a grant
//! that still holds, an open project, and an unrestricted caller.

use ai_memory_core::{
    FeedbackKind, NewPage, NewUser, PagePath, ProjectId, Tier, UserId, WorkspaceId,
};
use ai_memory_store::{
    AccessMode, DecayParams, GrantLevel, ProjectAccess, ResolvedScope, ScopeCaller, Store,
    StoreError, WriterHandle, authorize_scope_for_caller,
};

struct Fixture {
    _tmp: tempfile::TempDir,
    store: Store,
    ws: WorkspaceId,
    restricted: ProjectId,
    open: ProjectId,
    alice: UserId,
}

const PATH: &str = "notes/queue.md";

async fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let restricted = store
        .writer
        .get_or_create_project(ws, "restricted", None)
        .await
        .unwrap();
    let open = store
        .writer
        .get_or_create_project(ws, "open", None)
        .await
        .unwrap();
    store
        .writer
        .set_access_mode(restricted, AccessMode::Restricted)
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
            ai_memory_core::UserRole::User,
            None,
            false,
        )
        .await
        .unwrap();
    store
        .writer
        .grant_memory(alice, restricted, GrantLevel::Write, None)
        .await
        .unwrap();
    for project in [restricted, open] {
        store
            .writer
            .upsert_page(NewPage {
                workspace_id: ws,
                project_id: project,
                path: PagePath::new(PATH).unwrap(),
                title: "Queue".into(),
                body: "The queue is bounded.".into(),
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
    Fixture {
        _tmp: tmp,
        store,
        ws,
        restricted,
        open,
        alice,
    }
}

/// The up-front check a write path makes, then the handle it writes through.
async fn checked_writer(f: &Fixture, caller: ScopeCaller, project: ProjectId) -> WriterHandle {
    authorize_scope_for_caller(
        &f.store.reader,
        Some(&f.store.writer),
        ResolvedScope {
            workspace_id: f.ws,
            project_id: project,
        },
        caller,
        ProjectAccess::Write,
    )
    .await
    .expect("the up-front check admits the caller");
    f.store
        .writer
        .for_caller(caller, &[(f.ws, project, ProjectAccess::Write)])
}

async fn flag_stale(
    writer: &WriterHandle,
    ws: WorkspaceId,
    project: ProjectId,
) -> Result<(), StoreError> {
    writer
        .record_page_feedback(
            ws,
            project,
            PagePath::new(PATH).unwrap(),
            FeedbackKind::Stale,
            None,
            None,
            DecayParams::default(),
        )
        .await
        .map(|recorded| assert!(recorded.is_some(), "the page exists"))
}

async fn findings(f: &Fixture, project: ProjectId) -> usize {
    f.store
        .reader
        .open_feedback_findings(f.ws, project)
        .await
        .unwrap()
        .len()
}

#[tokio::test]
async fn a_write_is_refused_when_the_grant_is_revoked_after_the_check() {
    let f = fixture().await;
    let writer = checked_writer(&f, ScopeCaller::User(f.alice), f.restricted).await;

    // The revocation lands between the check and the write.
    assert!(
        f.store
            .writer
            .revoke_memory(f.alice, f.restricted, None)
            .await
            .unwrap()
    );

    let refused = flag_stale(&writer, f.ws, f.restricted).await;
    assert!(
        matches!(refused, Err(StoreError::Forbidden(_))),
        "the write must be refused as forbidden: {refused:?}"
    );
    assert_eq!(findings(&f, f.restricted).await, 0, "nothing was recorded");

    // The refusal is sticky for the rest of the request, even once the grant
    // is back: the request was authorized for access it then lost.
    f.store
        .writer
        .grant_memory(f.alice, f.restricted, GrantLevel::Write, None)
        .await
        .unwrap();
    assert!(matches!(
        writer.recheck_access().await,
        Err(StoreError::Forbidden(_))
    ));
}

#[tokio::test]
async fn a_downgrade_to_read_after_the_check_refuses_the_write() {
    let f = fixture().await;
    let writer = checked_writer(&f, ScopeCaller::User(f.alice), f.restricted).await;
    f.store
        .writer
        .grant_memory(f.alice, f.restricted, GrantLevel::Read, None)
        .await
        .unwrap();

    assert!(matches!(
        writer.recheck_access().await,
        Err(StoreError::Forbidden(_))
    ));
    assert!(matches!(
        flag_stale(&writer, f.ws, f.restricted).await,
        Err(StoreError::Forbidden(_))
    ));
    assert_eq!(findings(&f, f.restricted).await, 0);
}

#[tokio::test]
async fn a_write_lands_when_the_grant_holds() {
    let f = fixture().await;
    let writer = checked_writer(&f, ScopeCaller::User(f.alice), f.restricted).await;

    writer.recheck_access().await.expect("still granted");
    flag_stale(&writer, f.ws, f.restricted)
        .await
        .expect("a granted write lands");
    assert_eq!(findings(&f, f.restricted).await, 1);
}

/// An open project admits any user without a grant, and keeps doing so.
#[tokio::test]
async fn an_open_project_is_unaffected() {
    let f = fixture().await;
    f.store
        .writer
        .revoke_memory(f.alice, f.restricted, None)
        .await
        .unwrap();
    let writer = checked_writer(&f, ScopeCaller::User(f.alice), f.open).await;

    flag_stale(&writer, f.ws, f.open)
        .await
        .expect("an open project needs no grant");
    assert_eq!(findings(&f, f.open).await, 1);
}

/// Root and single-user installs carry the server's own authority, which no
/// grant narrows: their handle is not gated at all.
#[tokio::test]
async fn an_unrestricted_caller_is_unaffected() {
    let f = fixture().await;
    let writer = checked_writer(&f, ScopeCaller::Unrestricted, f.restricted).await;
    f.store
        .writer
        .revoke_memory(f.alice, f.restricted, None)
        .await
        .unwrap();

    writer.recheck_access().await.expect("never gated");
    flag_stale(&writer, f.ws, f.restricted)
        .await
        .expect("an unrestricted write lands");
    assert_eq!(findings(&f, f.restricted).await, 1);
}
