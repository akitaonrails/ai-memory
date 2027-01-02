//! `GET /open-sessions` behind the real bearer middleware.
//!
//! This route exists so a non-root operator can finalize their own open
//! sessions (`ai-memory finalize-session` and `ai-memory run` on exit for
//! hookless harnesses), which `GET /admin/open-sessions` refuses on a
//! multi-user server. Every test here attempts a boundary crossing that
//! capability gating (`all_owners=true`), per-project grants, reserved
//! profile scopes, or owner filtering must refuse, with root, a granted
//! reader, or single-operator mode as the legitimate control.

use std::path::PathBuf;
use std::sync::Arc;

use ai_memory_core::profile::EffectiveProfileShare;
use ai_memory_core::{
    ActorContext, AgentKind, ApiCredentialId, DEFAULT_WORKSPACE_NAME, NewSession, NewUser,
    ProjectId, SessionId, UserId, UserRole, WorkspaceId,
};
use ai_memory_mcp::auth::{AuthState, require_bearer};
use ai_memory_mcp::open_sessions::{OpenSessionsState, router};
use ai_memory_store::{
    AccessMode, GrantLevel, Store, TokenPepper, create_profile_scope, generate_api_key, hash_token,
};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;

const ROOT: &str = "root-token";
const PROXY_TOKEN: &str = "proxy-bearer-token";
const ISSUER: &str = "https://idp.example";
const ROOT_SUB: &str = "oidc-root";

struct Fixture {
    app: Router,
    store: Store,
    ws: WorkspaceId,
    default_ws: WorkspaceId,
    open_proj: ProjectId,
    secret_proj: ProjectId,
    read_only_proj: ProjectId,
    alice_id: UserId,
    bob_id: UserId,
    alice: String,
    _tmp: TempDir,
}

async fn fixture() -> Fixture {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store.writer.get_or_create_workspace("w").await.unwrap();
    let default_ws = store
        .writer
        .get_or_create_workspace(DEFAULT_WORKSPACE_NAME)
        .await
        .unwrap();
    let open_proj = store
        .writer
        .get_or_create_project(ws, "open", None)
        .await
        .unwrap();
    let secret_proj = store
        .writer
        .get_or_create_project(ws, "secret", None)
        .await
        .unwrap();
    let read_only_proj = store
        .writer
        .get_or_create_project(ws, "read-only", None)
        .await
        .unwrap();
    for project in [secret_proj, read_only_proj] {
        store
            .writer
            .set_access_mode(project, AccessMode::Restricted)
            .await
            .unwrap();
    }
    let pepper = TokenPepper::new("open-sessions-routes");
    let alice_id = store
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
    let bob_id = store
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
        .grant_memory(alice_id, read_only_proj, GrantLevel::Read, None)
        .await
        .unwrap();
    let alice = generate_api_key().unwrap();
    store
        .writer
        .create_api_credential(
            ApiCredentialId::new(),
            alice_id,
            "test".into(),
            hash_token(&alice, &pepper),
            None,
        )
        .await
        .unwrap();

    let auth = Arc::new(AuthState::new(Some(ROOT.into())).with_multiuser(
        pepper,
        store.reader.clone(),
        store.writer.clone(),
    ));
    let app = router(OpenSessionsState {
        reader: store.reader.clone(),
        trusted_proxy_identity: false,
    })
    .layer(axum::middleware::from_fn_with_state(auth, require_bearer));

    Fixture {
        app,
        store,
        ws,
        default_ws,
        open_proj,
        secret_proj,
        read_only_proj,
        alice_id,
        bob_id,
        alice,
        _tmp: tmp,
    }
}

impl Fixture {
    async fn seed_session(
        &self,
        ws: WorkspaceId,
        project: ProjectId,
        agent: AgentKind,
        owner: Option<&str>,
        cwd: &str,
        ended: bool,
    ) -> SessionId {
        let id = SessionId::new();
        self.store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id,
                workspace_id: ws,
                project_id: project,
                agent_kind: agent,
                cwd: Some(PathBuf::from(cwd)),
                actor_user: owner.map(str::to_owned),
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        if ended {
            self.store.writer.end_session(id, None).await.unwrap();
        }
        id
    }

    async fn get(&self, token: Option<&str>, uri: &str) -> (StatusCode, Value) {
        let mut req = Request::builder().uri(uri);
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        reply(self.app.clone(), req.body(Body::empty()).unwrap()).await
    }
}

async fn reply(app: Router, req: Request<Body>) -> (StatusCode, Value) {
    let response = app.oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn session_ids(body: &Value) -> Vec<&str> {
    body["sessions"]
        .as_array()
        .expect("sessions array")
        .iter()
        .map(|s| s["session_id"].as_str().expect("session_id string"))
        .collect()
}

/// A database user lists their own open sessions (plus unowned legacy rows),
/// never a colleague's — even when naming the colleague's exact session id.
#[tokio::test]
async fn a_database_user_lists_only_their_own_open_sessions() {
    let f = fixture().await;
    let alice_open = f
        .seed_session(
            f.ws,
            f.open_proj,
            AgentKind::AntigravityCli,
            Some("user:alice"),
            "/work/alice-open",
            false,
        )
        .await;
    let alice_ended = f
        .seed_session(
            f.ws,
            f.open_proj,
            AgentKind::AntigravityCli,
            Some("user:alice"),
            "/work/alice-ended",
            true,
        )
        .await;
    let unowned = f
        .seed_session(
            f.ws,
            f.open_proj,
            AgentKind::AntigravityCli,
            None,
            "/work/legacy",
            false,
        )
        .await;
    let bob_open = f
        .seed_session(
            f.ws,
            f.open_proj,
            AgentKind::AntigravityCli,
            Some("user:bob"),
            "/work/bob-private-cwd-sentinel",
            false,
        )
        .await;

    let (status, body) = f
        .get(
            Some(&f.alice),
            "/open-sessions?workspace=w&project=open&agent=antigravity-cli&all=true",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids = session_ids(&body);
    assert!(ids.contains(&alice_open.to_string().as_str()));
    assert!(ids.contains(&unowned.to_string().as_str()));
    assert!(!ids.contains(&bob_open.to_string().as_str()));
    assert!(!ids.contains(&alice_ended.to_string().as_str()));
    assert!(!body.to_string().contains("bob-private-cwd-sentinel"));

    // Naming Bob's exact session id does not expose it.
    let (status, body) = f
        .get(
            Some(&f.alice),
            &format!(
                "/open-sessions?workspace=w&project=open&agent=antigravity-cli&session_id={bob_open}"
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(session_ids(&body).is_empty(), "{body}");

    // Control: Alice can re-target her own ended session with include_ended=true.
    let (status, body) = f
        .get(
            Some(&f.alice),
            &format!(
                "/open-sessions?workspace=w&project=open&agent=antigravity-cli&session_id={alice_ended}&include_ended=true"
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(session_ids(&body), vec![alice_ended.to_string().as_str()]);
}

/// An ungranted database user is refused on a restricted project even for a
/// session they own or name by exact id, without leaking cwd or session id.
#[tokio::test]
async fn an_ungranted_user_cannot_list_a_restricted_projects_open_sessions() {
    let f = fixture().await;
    let secret_alice = f
        .seed_session(
            f.ws,
            f.secret_proj,
            AgentKind::AntigravityCli,
            Some("user:alice"),
            "/restricted/secret-cwd-sentinel",
            false,
        )
        .await;
    let ro_alice = f
        .seed_session(
            f.ws,
            f.read_only_proj,
            AgentKind::AntigravityCli,
            Some("user:alice"),
            "/read-only/alice",
            false,
        )
        .await;
    let ro_bob = f
        .seed_session(
            f.ws,
            f.read_only_proj,
            AgentKind::AntigravityCli,
            Some("user:bob"),
            "/read-only/bob-sentinel",
            false,
        )
        .await;

    for uri in [
        "/open-sessions?workspace=w&project=secret&agent=antigravity-cli&all=true".to_owned(),
        format!(
            "/open-sessions?workspace=w&project=secret&agent=antigravity-cli&session_id={secret_alice}"
        ),
    ] {
        let (status, body) = f.get(Some(&f.alice), &uri).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
        assert!(!body.to_string().contains("secret-cwd-sentinel"), "{body}");
        assert!(
            !body.to_string().contains(&secret_alice.to_string()),
            "{body}"
        );
    }

    // Control 1: a Read grant admits Alice to her own session (still not Bob's).
    let (status, body) = f
        .get(
            Some(&f.alice),
            "/open-sessions?workspace=w&project=read-only&agent=antigravity-cli&all=true",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids = session_ids(&body);
    assert_eq!(ids, vec![ro_alice.to_string().as_str()]);
    assert!(!ids.contains(&ro_bob.to_string().as_str()));

    // Control 2: root is not subject to project grants.
    let (status, body) = f
        .get(
            Some(ROOT),
            "/open-sessions?workspace=w&project=secret&agent=antigravity-cli&all_owners=true&all=true",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(session_ids(&body), vec![secret_alice.to_string().as_str()]);
}

/// A database user cannot read open sessions in another user's private
/// `_profile.<user_id>` project.
#[tokio::test]
async fn a_user_cannot_list_a_foreign_private_profile_project() {
    let f = fixture().await;
    let bob_profile = create_profile_scope(
        &f.store.reader,
        &f.store.writer,
        EffectiveProfileShare::User,
        f.default_ws,
        Some(f.bob_id),
    )
    .await
    .unwrap();
    let bob_profile_name = ai_memory_core::profile::user_profile_project(f.bob_id);
    let bob_session = f
        .seed_session(
            f.default_ws,
            bob_profile.project_id,
            AgentKind::Codex,
            Some("user:bob"),
            "/private/bob-profile-sentinel",
            false,
        )
        .await;

    let alice_profile = create_profile_scope(
        &f.store.reader,
        &f.store.writer,
        EffectiveProfileShare::User,
        f.default_ws,
        Some(f.alice_id),
    )
    .await
    .unwrap();
    let alice_profile_name = ai_memory_core::profile::user_profile_project(f.alice_id);
    let alice_session = f
        .seed_session(
            f.default_ws,
            alice_profile.project_id,
            AgentKind::Codex,
            Some("user:alice"),
            "/private/alice-profile",
            false,
        )
        .await;

    let (status, body) = f
        .get(
            Some(&f.alice),
            &format!(
                "/open-sessions?workspace={DEFAULT_WORKSPACE_NAME}&project={bob_profile_name}&agent=codex&all=true"
            ),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!body.to_string().contains("bob-profile-sentinel"), "{body}");

    // Controls: Alice reads her own profile project; root reads Bob's.
    let (status, body) = f
        .get(
            Some(&f.alice),
            &format!(
                "/open-sessions?workspace={DEFAULT_WORKSPACE_NAME}&project={alice_profile_name}&agent=codex&all=true"
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(session_ids(&body), vec![alice_session.to_string().as_str()]);

    let (status, body) = f
        .get(
            Some(ROOT),
            &format!(
                "/open-sessions?workspace={DEFAULT_WORKSPACE_NAME}&project={bob_profile_name}&agent=codex&all_owners=true&all=true"
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(session_ids(&body), vec![bob_session.to_string().as_str()]);
}

/// `all_owners=true` requires `Capability::Admin` once operators are
/// distinguished — refusing both database users and non-root trusted-proxy
/// callers — while preserving root access and single-operator deployments.
#[tokio::test]
async fn all_owners_requires_admin_for_db_users_and_non_root_proxy_callers() {
    // Part A: DB-user multi-user deployment.
    let f = fixture().await;
    let alice_open = f
        .seed_session(
            f.ws,
            f.open_proj,
            AgentKind::AntigravityCli,
            Some("user:alice"),
            "/work/alice",
            false,
        )
        .await;
    let bob_open = f
        .seed_session(
            f.ws,
            f.open_proj,
            AgentKind::AntigravityCli,
            Some("user:bob"),
            "/work/bob-all-owners-sentinel",
            false,
        )
        .await;

    for uri in [
        "/open-sessions?workspace=w&project=open&agent=antigravity-cli&all_owners=true&all=true",
        // Non-existent project still returns 403 before scope lookup (no existence oracle).
        "/open-sessions?workspace=w&project=does-not-exist&agent=antigravity-cli&all_owners=true",
    ] {
        let (status, body) = f.get(Some(&f.alice), uri).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
        assert!(
            !body.to_string().contains("bob-all-owners-sentinel"),
            "{body}"
        );
    }

    // Control: root sees both operators with all_owners=true.
    let (status, body) = f
        .get(
            Some(ROOT),
            "/open-sessions?workspace=w&project=open&agent=antigravity-cli&all_owners=true&all=true",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids = session_ids(&body);
    assert!(ids.contains(&alice_open.to_string().as_str()));
    assert!(ids.contains(&bob_open.to_string().as_str()));

    // Part B: Trusted-proxy deployment with NO database users rows.
    let proxy_tmp = TempDir::new().unwrap();
    let proxy_store = Store::open(proxy_tmp.path()).unwrap();
    let p_ws = proxy_store
        .writer
        .get_or_create_workspace(DEFAULT_WORKSPACE_NAME)
        .await
        .unwrap();
    let p_open = proxy_store
        .writer
        .get_or_create_project(p_ws, "open", None)
        .await
        .unwrap();
    let private_owner = UserId::new();
    let p_private_name = ai_memory_core::profile::user_profile_project(private_owner);
    let p_private = proxy_store
        .writer
        .get_or_create_project(p_ws, &p_private_name, None)
        .await
        .unwrap();
    let proxy_alice_sid = SessionId::new();
    let proxy_bob_sid = SessionId::new();
    for (sid, proj, owner) in [
        (proxy_alice_sid, p_open, "user:alice"),
        (proxy_bob_sid, p_open, "user:bob"),
        (SessionId::new(), p_private, "user:alice"),
    ] {
        proxy_store
            .writer
            .begin_session(NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: p_ws,
                project_id: proj,
                agent_kind: AgentKind::AntigravityCli,
                cwd: Some(PathBuf::from("/proxy/work")),
                actor_user: Some(owner.into()),
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
    }
    let proxy_auth = Arc::new(
        AuthState::new(Some(ROOT.into()))
            .with_root_actor(ActorContext {
                issuer: Some(ISSUER.into()),
                sub: Some(ROOT_SUB.into()),
                ..ActorContext::default()
            })
            .with_trusted_proxy_bearer(PROXY_TOKEN),
    );
    let proxy_app = router(OpenSessionsState {
        reader: proxy_store.reader.clone(),
        trusted_proxy_identity: true,
    })
    .layer(axum::middleware::from_fn_with_state(
        proxy_auth,
        require_bearer,
    ));

    // Non-root proxy user sees only their own session on an open project.
    let (status, body) = reply(
        proxy_app.clone(),
        Request::builder()
            .uri(format!(
                "/open-sessions?workspace={DEFAULT_WORKSPACE_NAME}&project=open&agent=antigravity-cli&all=true"
            ))
            .header("authorization", format!("Bearer {PROXY_TOKEN}"))
            .header("x-memory-actor-user", "alice")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        session_ids(&body),
        vec![proxy_alice_sid.to_string().as_str()]
    );

    // Non-root proxy user is refused all_owners=true and private profile scopes.
    for uri in [
        format!(
            "/open-sessions?workspace={DEFAULT_WORKSPACE_NAME}&project=open&agent=antigravity-cli&all_owners=true&all=true"
        ),
        format!(
            "/open-sessions?workspace={DEFAULT_WORKSPACE_NAME}&project={p_private_name}&agent=antigravity-cli&all=true"
        ),
    ] {
        let (status, body) = reply(
            proxy_app.clone(),
            Request::builder()
                .uri(&uri)
                .header("authorization", format!("Bearer {PROXY_TOKEN}"))
                .header("x-memory-actor-user", "alice")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
    }

    // Control: proxy root OIDC identity is allowed all_owners=true.
    let (status, body) = reply(
        proxy_app,
        Request::builder()
            .uri(format!(
                "/open-sessions?workspace={DEFAULT_WORKSPACE_NAME}&project=open&agent=antigravity-cli&all_owners=true&all=true"
            ))
            .header("authorization", format!("Bearer {PROXY_TOKEN}"))
            .header("x-memory-actor-issuer", ISSUER)
            .header("x-memory-actor-sub", ROOT_SUB)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids = session_ids(&body);
    assert!(ids.contains(&proxy_alice_sid.to_string().as_str()));
    assert!(ids.contains(&proxy_bob_sid.to_string().as_str()));

    // Part C: Single-operator deployment (no DB users, no trusted proxy)
    // keeps all_owners=true working without authentication.
    let single_tmp = TempDir::new().unwrap();
    let single_store = Store::open(single_tmp.path()).unwrap();
    let s_ws = single_store
        .writer
        .get_or_create_workspace("w")
        .await
        .unwrap();
    let s_proj = single_store
        .writer
        .get_or_create_project(s_ws, "open", None)
        .await
        .unwrap();
    let s_sid = SessionId::new();
    single_store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: s_sid,
            workspace_id: s_ws,
            project_id: s_proj,
            agent_kind: AgentKind::AntigravityCli,
            cwd: None,
            actor_user: Some("user:solo".into()),
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    let single_auth = Arc::new(AuthState::new(None));
    let single_app = router(OpenSessionsState {
        reader: single_store.reader.clone(),
        trusted_proxy_identity: false,
    })
    .layer(axum::middleware::from_fn_with_state(
        single_auth,
        require_bearer,
    ));
    let (status, body) = reply(
        single_app,
        Request::builder()
            .uri("/open-sessions?workspace=w&project=open&agent=antigravity-cli&all_owners=true&all=true")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(session_ids(&body), vec![s_sid.to_string().as_str()]);
}

#[tokio::test]
async fn missing_or_unknown_bearer_is_refused_and_missing_project_is_json_404() {
    let f = fixture().await;
    for token in [None, Some("unknown-token")] {
        let (status, _) = f
            .get(
                token,
                "/open-sessions?workspace=w&project=open&agent=antigravity-cli",
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}");
    }

    // Unknown scope returns a JSON 404 (distinguished from a missing route by
    // the CLI fallback) and never auto-creates the project.
    let (status, body) = f
        .get(
            Some(&f.alice),
            "/open-sessions?workspace=w&project=typo&agent=antigravity-cli",
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body["error"].is_string(), "{body}");
    assert!(
        f.store
            .reader
            .find_project(f.ws, "typo".into())
            .await
            .unwrap()
            .is_none(),
        "GET /open-sessions must never auto-create scopes"
    );

    // Invalid query combinations fail closed with 400.
    let sid = SessionId::new();
    for bad in [
        format!(
            "/open-sessions?workspace=w&project=open&agent=antigravity-cli&all=true&session_id={sid}"
        ),
        "/open-sessions?workspace=w&project=open&agent=antigravity-cli&include_ended=true"
            .to_owned(),
        "/open-sessions?workspace=w&project=open&agent=not-a-harness".to_owned(),
    ] {
        let (status, body) = f.get(Some(&f.alice), &bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
}
