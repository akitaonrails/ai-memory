//! A managed session's unscoped MCP calls stay in the project its
//! `ai-memory run` launch resolved (#2620).
//!
//! Two managed sessions of one operator share a server: Claude Code in
//! `acme-api` through the session-aware bridge, Codex in `acme-web` over direct
//! HTTP, where the only thing naming the session is Codex's own per-call
//! metadata. The tests drive the real hook ingress and MCP service, and check
//! that the binding narrows a call to its launch and never widens access.

use ai_memory_core::{ActorKey, AgentKind, ManagedRunId, ProjectId};
use ai_memory_store::{AccessMode, PrepareWorkstreamRun, WorkstreamSelection};
use serde_json::{Value, json};

use super::launch_scope_fallback::{Harness, harness};

const CLAUDE: &str = "11111111-1111-4111-8111-111111111111";
const CODEX: &str = "22222222-2222-4222-8222-222222222222";

/// The `_meta` Codex 0.179.0 sends on every `tools/call`, reduced to its ids.
fn codex_meta(session: &str) -> Value {
    json!({
        "threadId": session,
        "x-codex-turn-metadata": {"session_id": session, "thread_id": session},
    })
}

/// How a client names its session to the server.
#[derive(Clone, Copy)]
enum Client {
    Bridge(&'static str),
    Codex(&'static str),
    /// A static HTTP entry: no session at all.
    Static,
}

impl Harness {
    /// An `ai-memory run` of `agent` in `project`, linked to `session` as the
    /// launch does.
    async fn managed_run(
        &self,
        project: ProjectId,
        cwd: &str,
        agent: AgentKind,
        session: &str,
        owner: &str,
    ) -> ManagedRunId {
        let run = self
            .store
            .writer
            .prepare_workstream_run_owned(
                PrepareWorkstreamRun {
                    workspace_id: self.workspace,
                    project_id: project,
                    scope_by_id: false,
                    repo_fingerprint: format!("repo-{session}"),
                    worktree_fingerprint: format!("tree-{session}"),
                    cwd: cwd.into(),
                    agent,
                    automatic_harness: false,
                    available_agents: Vec::new(),
                    selection: WorkstreamSelection::Current,
                    lease_owner: format!("host:{session}"),
                },
                Some(owner.into()),
            )
            .await
            .unwrap();
        assert!(
            self.store
                .writer
                .link_managed_run_session(run.run_id, agent, session)
                .await
                .unwrap()
        );
        run.run_id
    }

    async fn ask(&self, client: Client, tool: &str, arguments: Value) -> (String, bool) {
        let (session, meta) = match client {
            Client::Bridge(session) => (session, json!({})),
            Client::Codex(session) => ("", codex_meta(session)),
            Client::Static => ("", json!({})),
        };
        self.call_with_meta(session, None, meta, tool, arguments)
            .await
    }

    /// Whether an unscoped search from `client` finds `term`'s page.
    async fn finds(&self, client: Client, term: &str) -> bool {
        let (text, failed) = self
            .ask(client, "memory_query", json!({"query": term}))
            .await;
        assert!(!failed, "{text}");
        text.contains("notes/marker.md")
    }

    async fn write(&self, client: Client, path: &str) -> (String, bool) {
        self.ask(
            client,
            "memory_write_page",
            json!({"path": path, "body": "x"}),
        )
        .await
    }

    /// Point `session`'s own pointer at `project`, as a tool call into another
    /// checkout does.
    fn drift(&self, session: &str, project: ProjectId) {
        self.active.set_for(
            &ActorKey {
                user: Some("user:alice".into()),
                session_id: Some(session.into()),
            },
            self.workspace,
            project,
            false,
        );
    }
}

/// The reported case, both directions: whichever project was active last, each
/// session reads and writes its own, and a drifted pointer of its own does not
/// move it either. `/clear` starts a new native id in the hooks while the
/// bridge keeps its launch-time one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_managed_sessions_never_bleed_into_each_other() {
    let h = harness().await;
    let (claude, codex) = (Client::Bridge(CLAUDE), Client::Codex(CODEX));
    h.managed_run(
        h.api,
        "/work/api",
        AgentKind::ClaudeCode,
        CLAUDE,
        "user:alice",
    )
    .await;
    h.managed_run(h.web, "/work/web", AgentKind::Codex, CODEX, "user:alice")
        .await;

    for (round, last_active) in ["acme-api", "acme-web", "acme-api"].into_iter().enumerate() {
        // A third session makes one project the most recent one.
        h.session_start(&format!("other-{round}"), last_active)
            .await;
        assert!(h.finds(claude, "apievidence").await, "{last_active}");
        assert!(!h.finds(claude, "webevidence").await, "{last_active}");
        assert!(h.finds(codex, "webevidence").await, "{last_active}");
        assert!(!h.finds(codex, "apievidence").await, "{last_active}");

        let (from_claude, from_codex) = (
            format!("notes/claude-{round}.md"),
            format!("notes/codex-{round}.md"),
        );
        assert!(!h.write(claude, &from_claude).await.1);
        assert!(!h.write(codex, &from_codex).await.1);
        assert!(h.page_in(h.api, &from_claude).await);
        assert!(!h.page_in(h.web, &from_claude).await);
        assert!(h.page_in(h.web, &from_codex).await);
        assert!(!h.page_in(h.api, &from_codex).await);
    }

    // Each session's own pointer now names the other project.
    h.drift(CLAUDE, h.web);
    h.drift(CODEX, h.api);
    // `/clear` in A: the hooks publish a new id, the bridge keeps the old one.
    h.session_start("33333333-3333-4333-8333-333333333333", "acme-api")
        .await;
    assert!(h.finds(claude, "apievidence").await);
    assert!(!h.finds(claude, "webevidence").await);
    assert!(h.finds(codex, "webevidence").await);
    assert!(!h.write(claude, "notes/after-clear.md").await.1);
    assert!(!h.write(codex, "notes/after-drift.md").await.1);
    assert!(h.page_in(h.api, "notes/after-clear.md").await);
    assert!(h.page_in(h.web, "notes/after-drift.md").await);

    // Control: a scope the call names is kept.
    let (text, failed) = h
        .ask(
            claude,
            "memory_query",
            json!({"query": "webevidence", "workspace": "default", "project": "acme-web"}),
        )
        .await;
    assert!(!failed && text.contains("notes/marker.md"), "{text}");
}

/// The session id is a name the client supplies. Naming another operator's
/// run, a finished run or an unknown session binds nothing, and a run whose
/// project the caller may not read is refused instead of read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_id_never_borrows_a_run_that_is_not_the_callers_live_one() {
    let h = harness().await;
    h.session_start("other", "acme-api").await;
    let bobs = "44444444-4444-4444-8444-444444444444";
    let finished = "55555555-5555-4555-8555-555555555555";
    let unknown = "66666666-6666-4666-8666-666666666666";
    h.managed_run(h.web, "/bob/web", AgentKind::Codex, bobs, "user:bob")
        .await;
    let done = h
        .managed_run(h.web, "/work/web", AgentKind::Codex, finished, "user:alice")
        .await;
    // Control: the run binds while it is live.
    assert!(h.finds(Client::Codex(finished), "webevidence").await);
    assert!(h.store.writer.cancel_managed_run(done).await.unwrap());

    for session in [bobs, finished, unknown] {
        for client in [Client::Codex(session), Client::Bridge(session)] {
            assert!(!h.finds(client, "webevidence").await, "{session}");
            h.write(client, "notes/borrowed.md").await;
        }
        // A Codex id the server knows nothing about changes nothing: the call
        // resolves like a static client's.
        assert!(h.finds(Client::Codex(session), "apievidence").await);
        assert!(!h.write(Client::Codex(session), "notes/plain.md").await.1);
    }
    assert!(!h.page_in(h.web, "notes/borrowed.md").await);
    assert!(h.page_in(h.api, "notes/plain.md").await);

    // Her own live run, in a project she has since lost access to.
    let revoked = "77777777-7777-4777-8777-777777777777";
    h.managed_run(h.web, "/work/web2", AgentKind::Codex, revoked, "user:alice")
        .await;
    h.store
        .writer
        .set_access_mode(h.web, AccessMode::Restricted)
        .await
        .unwrap();
    let (text, failed) = h
        .ask(
            Client::Codex(revoked),
            "memory_query",
            json!({"query": "webevidence"}),
        )
        .await;
    assert!(failed, "the restricted project must refuse: {text}");
    assert!(!text.contains("notes/marker.md"), "{text}");
    let (text, failed) = h.write(Client::Codex(revoked), "notes/revoked.md").await;
    assert!(failed, "{text}");
    for project in [h.api, h.web] {
        assert!(!h.page_in(project, "notes/revoked.md").await);
    }
}

/// Without a managed run nothing moves: a static client still reads the last
/// active project, and a Codex whose hooks published reads its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unmanaged_clients_keep_their_routing() {
    let h = harness().await;
    h.session_start(CODEX, "acme-web").await;
    h.session_start("other", "acme-api").await;
    assert!(h.finds(Client::Static, "apievidence").await);
    assert!(h.finds(Client::Codex(CODEX), "webevidence").await);
    assert!(!h.finds(Client::Codex(CODEX), "apievidence").await);
}

/// A `cwd` in another registered checkout is a destination the caller stated,
/// so it outranks the binding; one inside the launch directory that matches no
/// checkout does not reach the pointer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stated_checkout_outranks_the_binding_and_an_unmatched_one_does_not_escape_it() {
    let h = harness().await;
    let other = h
        .store
        .writer
        .get_or_create_project(h.workspace, "other-repo", Some("/work/other".into()))
        .await
        .unwrap();
    h.managed_run(h.web, "/work/web", AgentKind::Codex, CODEX, "user:alice")
        .await;
    h.drift(CODEX, h.api);
    for (cwd, path, expected) in [
        ("/work/other/src", "notes/stated.md", other),
        ("/work/web/src", "notes/inside.md", h.web),
    ] {
        let (text, failed) = h
            .ask(
                Client::Codex(CODEX),
                "memory_write_page",
                json!({"path": path, "body": "x", "cwd": cwd}),
            )
            .await;
        assert!(!failed, "{text}");
        for project in [other, h.web, h.api] {
            assert_eq!(h.page_in(project, path).await, project == expected, "{cwd}");
        }
    }
}

/// An explicit handoff records whether its project was a guess, which is what
/// a managed start reads before it claims one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handoff_records_whether_its_project_was_guessed() {
    let h = harness().await;
    h.session_start("other", "acme-api").await;
    h.managed_run(h.web, "/work/web", AgentKind::Codex, CODEX, "user:alice")
        .await;
    for (client, extra, uncertain) in [
        (Client::Static, json!({}), true),
        (Client::Static, json!({"cwd": "/nowhere"}), true),
        (
            Client::Static,
            json!({"workspace": "default", "project": "acme-api"}),
            false,
        ),
        (Client::Bridge("other"), json!({}), false),
        (Client::Codex(CODEX), json!({}), false),
    ] {
        let mut arguments = json!({"summary": "s"});
        arguments
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (text, failed) = h.ask(client, "memory_handoff_begin", arguments).await;
        assert!(!failed, "{text}");
        let id = serde_json::from_str::<Value>(&text).unwrap()["handoff_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            h.store
                .reader
                .handoff_origin_is_uncertain(id, Some("/work/x".into()))
                .await
                .unwrap(),
            uncertain,
            "{extra}"
        );
    }
}
