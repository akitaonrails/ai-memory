//! `managed_run_lease_states`: which managed-run lease a recent session's
//! work belongs to, observed at a fixed server time (#3013).
//!
//! A session's `ended: false` cannot tell a quiet run holding a valid lease
//! from one whose lease lapsed. The lease state names exactly one run, linked
//! to the native session during that run, inside the resolved scope and
//! visible to the caller; everything else reads `unknown`, never a guess by
//! timestamp.

use ai_memory_core::{ActorContext, IdentityKey, OwnerFilter, ProjectId, SessionId, WorkspaceId};
use ai_memory_store::{ManagedRunLeaseState as Lease, Store};
use rusqlite::{Connection, params};

const NOW: i64 = 1_700_000_000_000_000;
const DEADLINE: i64 = NOW + 1_000;

fn id(n: u8) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[15] = n;
    b
}

fn ws() -> WorkspaceId {
    WorkspaceId::from_slice(&id(1)).unwrap()
}

fn proj(n: u8) -> ProjectId {
    ProjectId::from_slice(&id(n)).unwrap()
}

fn session(n: u8) -> SessionId {
    SessionId::from_slice(&id(n)).unwrap()
}

fn operator(name: &str) -> String {
    IdentityKey::User(name.into()).storage_key()
}

fn filter_for(name: &str) -> OwnerFilter {
    OwnerFilter::for_actor_context(&ActorContext {
        user: Some(name.into()),
        ..ActorContext::default()
    })
}

fn ts(us: i64) -> jiff::Timestamp {
    jiff::Timestamp::from_microsecond(us).unwrap()
}

struct Run<'a> {
    n: u8,
    project: u8,
    agent: &'a str,
    native: String,
    linked: bool,
    state: &'a str,
    lease_expires_at: i64,
    owner: Option<String>,
}

fn run(n: u8, native: String, linked: bool, state: &str, lease_expires_at: i64) -> Run<'_> {
    Run {
        n,
        project: 2,
        agent: "claude-code",
        native,
        linked,
        state,
        lease_expires_at,
        owner: None,
    }
}

fn native(n: u8) -> String {
    session(n).to_string()
}

/// Runs in `proj-2` (each on its own workstream) unless noted:
/// - 40: linked, active, lease until `DEADLINE` (a quiet, renewed run);
/// - 41: linked, finished, lease long past;
/// - 42: linked, expired;
/// - 43: two linked runs share the native id;
/// - 44: carried over from the workstream, never linked during the run;
/// - 45: no run at all;
/// - 46: linked, active, owned by bob;
/// - 47: linked, active, but on a workstream in `proj-3`;
/// - 48: a non-UUID native id (`codex-thread`), linked, finished, `codex`.
fn seed(db_path: &std::path::Path) {
    let conn = Connection::open(db_path).unwrap();
    conn.execute(
        "INSERT INTO workspaces (id, name, created_at) VALUES (?1, 'w', ?2)",
        params![&id(1)[..], NOW],
    )
    .unwrap();
    for (n, name) in [(2u8, "proj-2"), (3, "proj-3")] {
        conn.execute(
            "INSERT INTO projects (id, workspace_id, name, repo_path, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![&id(n)[..], &id(1)[..], name, format!("/w/{name}"), NOW],
        )
        .unwrap();
    }
    let runs = [
        run(100, native(40), true, "active", DEADLINE),
        run(101, native(41), true, "finished", NOW - 10),
        run(102, native(42), true, "expired", NOW),
        run(103, native(43), true, "finished", NOW),
        run(104, native(43), true, "active", DEADLINE),
        run(105, native(44), false, "active", DEADLINE),
        Run {
            owner: Some(operator("bob")),
            ..run(106, native(46), true, "active", DEADLINE)
        },
        Run {
            project: 3,
            ..run(107, native(47), true, "active", DEADLINE)
        },
        Run {
            agent: "codex",
            ..run(108, "codex-thread".into(), true, "finished", NOW)
        },
    ];
    for r in runs {
        conn.execute(
            "INSERT INTO workstreams (id, workspace_id, project_id, repo_fingerprint, \
             worktree_fingerprint, name, cwd, created_at, selected_at, updated_at) \
             VALUES (?1, ?2, ?3, 'repo', 'tree', ?4, '/w', ?5, ?5, ?5)",
            params![
                &id(r.n)[..],
                &id(1)[..],
                &id(r.project)[..],
                format!("ws-{}", r.n),
                NOW
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO managed_runs (id, workstream_id, agent_kind, lease_owner, \
             native_session_id, state, lease_expires_at, started_at, \
             native_session_linked_at, owner_user) \
             VALUES (?1, ?1, ?2, 'launcher', ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                &id(r.n)[..],
                r.agent,
                r.native,
                r.state,
                r.lease_expires_at,
                NOW - 100,
                r.linked.then_some(NOW - 50),
                r.owner,
            ],
        )
        .unwrap();
    }
}

fn open_seeded() -> (tempfile::TempDir, Store) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    seed(store.db_path());
    (tmp, store)
}

async fn states(
    store: &Store,
    project: u8,
    filter: OwnerFilter,
    sessions: &[(u8, &str)],
    at: i64,
) -> Vec<Lease> {
    let sessions = sessions
        .iter()
        .map(|(n, agent)| (session(*n), (*agent).to_string()))
        .collect();
    store
        .reader
        .managed_run_lease_states(ws(), proj(project), filter, sessions, ts(at))
        .await
        .unwrap()
}

#[tokio::test]
async fn the_lease_is_read_against_the_observation_time() {
    let (_tmp, store) = open_seeded();
    let claude = |n| (n, "claude-code");
    let list = [claude(40), claude(41), claude(42)];
    // Before the deadline the quiet run still holds its lease.
    assert_eq!(
        states(&store, 2, OwnerFilter::Any, &list, DEADLINE - 1).await,
        [Lease::Current, Lease::Finished, Lease::Expired]
    );
    // At the deadline the row still says `active`, but the lease has lapsed.
    assert_eq!(
        states(&store, 2, OwnerFilter::Any, &list, DEADLINE).await,
        [Lease::Expired, Lease::Finished, Lease::Expired]
    );
}

#[tokio::test]
async fn shared_carried_over_or_missing_runs_read_unknown() {
    let (_tmp, store) = open_seeded();
    let list = [
        (43, "claude-code"),
        (44, "claude-code"),
        (45, "claude-code"),
    ];
    assert_eq!(
        states(&store, 2, OwnerFilter::Any, &list, NOW).await,
        [Lease::Unknown, Lease::Unknown, Lease::Unknown]
    );
}

#[tokio::test]
async fn the_harness_must_match_and_non_uuid_native_ids_resolve() {
    let (_tmp, store) = open_seeded();
    let codex = SessionId::from_native("codex-thread");
    let sessions = vec![
        (codex, "codex".to_string()),
        (codex, "claude-code".to_string()),
        (session(40), "codex".to_string()),
    ];
    let got = store
        .reader
        .managed_run_lease_states(ws(), proj(2), OwnerFilter::Any, sessions, ts(NOW))
        .await
        .unwrap();
    assert_eq!(got, [Lease::Finished, Lease::Unknown, Lease::Unknown]);
}

#[tokio::test]
async fn another_operators_run_is_never_described() {
    let (_tmp, store) = open_seeded();
    let list = [(46, "claude-code"), (40, "claude-code")];
    // Adversarial: alice learns nothing about bob's run; her shared run
    // still reads normally.
    assert_eq!(
        states(&store, 2, filter_for("alice"), &list, NOW).await,
        [Lease::Unknown, Lease::Current]
    );
    // An unattributed caller sees only shared runs.
    assert_eq!(
        states(&store, 2, OwnerFilter::Unattributed, &list, NOW).await,
        [Lease::Unknown, Lease::Current]
    );
    // Control: bob sees his own run.
    assert_eq!(
        states(&store, 2, filter_for("bob"), &list, NOW).await,
        [Lease::Current, Lease::Current]
    );
}

#[tokio::test]
async fn a_run_in_another_project_is_never_described() {
    let (_tmp, store) = open_seeded();
    let list = [(47, "claude-code")];
    // Adversarial: the run lives on a `proj-3` workstream.
    assert_eq!(
        states(&store, 2, OwnerFilter::Any, &list, NOW).await,
        [Lease::Unknown]
    );
    // Control: from its own project it reads current.
    assert_eq!(
        states(&store, 3, OwnerFilter::Any, &list, NOW).await,
        [Lease::Current]
    );
}

#[tokio::test]
async fn too_many_candidate_runs_read_unknown_rather_than_guess() {
    let (_tmp, store) = open_seeded();
    {
        let mut conn = Connection::open(store.db_path()).unwrap();
        let tx = conn.transaction().unwrap();
        let max = u32::try_from(ai_memory_store::MANAGED_RUN_LEASE_CANDIDATES_MAX).unwrap();
        for i in 0..max {
            let mut wid = [0u8; 16];
            wid[0] = 9;
            wid[12..].copy_from_slice(&i.to_be_bytes());
            tx.execute(
                "INSERT INTO workstreams (id, workspace_id, project_id, repo_fingerprint, \
                 worktree_fingerprint, name, cwd, created_at, selected_at, updated_at) \
                 VALUES (?1, ?2, ?3, 'repo', 'tree', ?4, '/w', ?5, ?5, ?5)",
                params![&wid[..], &id(1)[..], &id(2)[..], format!("bulk-{i}"), NOW],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO managed_runs (id, workstream_id, agent_kind, lease_owner, \
                 native_session_id, state, lease_expires_at, started_at, \
                 native_session_linked_at) \
                 VALUES (?1, ?1, 'claude-code', 'launcher', ?2, 'finished', ?3, ?3, ?3)",
                params![&wid[..], format!("bulk-{i}"), NOW],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }
    assert_eq!(
        states(&store, 2, OwnerFilter::Any, &[(41, "claude-code")], NOW).await,
        [Lease::Unknown]
    );
}
