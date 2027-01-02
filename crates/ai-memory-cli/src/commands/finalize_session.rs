//! `ai-memory finalize-session` — manually synthesize SessionEnd for an agent.

use std::path::Path;

use ai_memory_core::{AgentKind, SessionId};
use ai_memory_workstream::ManagedHarness;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::show::{terminal_body, terminal_text};
use crate::cli::FinalizeSessionArgs;
use crate::config::Config;
use crate::http_client::{
    ServerEndpoint, ServerResponseError, get_json, http_client, is_missing_route,
};

#[derive(Debug, Serialize)]
struct SessionEndPayload<'a> {
    session_id: String,
    cwd: &'a str,
}

#[derive(Debug, Serialize)]
struct HookBatchItem<'a> {
    url: String,
    body: SessionEndPayload<'a>,
}

#[derive(Debug, Deserialize)]
struct HookBatchAck {
    accepted: usize,
    results: Option<Vec<HookBatchResult>>,
}

#[derive(Debug, Deserialize)]
struct HookBatchResult {
    index: usize,
    outcome: String,
}

/// Response shape of `GET /open-sessions` (and legacy `GET /admin/open-sessions`).
#[derive(Debug, Deserialize)]
struct OpenSessionsResponse {
    sessions: Vec<OpenSessionEntry>,
}

/// One open session as reported by `GET /open-sessions`.
#[derive(Debug, Deserialize)]
struct OpenSessionEntry {
    session_id: String,
    cwd: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct FinalizeSessionReport {
    workspace: String,
    project: String,
    agent: String,
    finalized: Vec<String>,
}

/// Run the `finalize-session` subcommand.
///
/// # Errors
/// Returns an error if an explicit scope flag is empty, the configured server
/// cannot list the scope's open sessions, or the server rejects a synthetic
/// `session-end` hook.
pub async fn run(config: &Config, args: FinalizeSessionArgs) -> Result<()> {
    let i18n = &config.i18n;
    let (workspace, project, finalized) = finalize(config, &args).await?;
    let agent = args.agent;
    print_report(i18n, args, workspace, project, agent, finalized)
}

/// Finalizes the sessions `args` selects (open ones, plus the exact ended
/// session with `reopen`) and returns the scope and the ids it sent a
/// session-end for, without printing; `ai-memory run` reports on its own.
pub(crate) async fn finalize(
    config: &Config,
    args: &FinalizeSessionArgs,
) -> Result<(String, String, Vec<String>)> {
    super::refuse_empty_explicit(args.workspace.as_deref(), "--workspace")?;
    super::refuse_empty_explicit(args.project.as_deref(), "--project")?;
    let agent = args.agent;
    let (workspace, project) =
        super::resolve_scope(config, args.workspace.as_deref(), args.project.as_deref())?;
    let endpoint = ServerEndpoint::for_checkout(config).await?;
    let sessions = fetch_open_sessions(
        &endpoint,
        &workspace,
        &project,
        agent,
        args.all,
        args.all_owners,
        args.session_id,
        args.reopen,
    )
    .await?;
    if sessions.is_empty() {
        return Ok((workspace, project, Vec::new()));
    }

    let client = http_client();
    let fallback_cwd = effective_cwd(config)?;
    let mut finalized = Vec::with_capacity(sessions.len());
    for session in &sessions {
        if replays_prompts(agent, args.all_owners) {
            let cwd = session.cwd.as_deref().unwrap_or(fallback_cwd.as_str());
            replay_prompts(
                config,
                &endpoint,
                &workspace,
                &project,
                cwd,
                &session.session_id,
            )
            .await;
        }
        post_session_end_batch(
            &client,
            &endpoint,
            session,
            fallback_cwd.as_str(),
            &workspace,
            &project,
            agent,
            args.all_owners,
        )
        .await?;
        // A different session may have started while the server handled this
        // one. Retire only the fallback for the acknowledged session.
        super::hook::clear_matching_session_id(&config.data_dir, agent, &session.session_id);
        finalized.push(session.session_id.clone());
    }

    Ok((workspace, project, finalized))
}

/// Antigravity's hooks carry no prompt event. Current native hooks recover
/// prompts from the conversation's transcript; for a session they did not
/// (shell hooks, an older install), `agy`'s `history.jsonl` has them. Other
/// agents capture prompts live. `--all-owners` finalizes sessions owned by
/// other users, whose prompts this machine's history does not hold.
fn replays_prompts(agent: AgentKind, all_owners: bool) -> bool {
    agent == AgentKind::AntigravityCli && !all_owners
}

/// Send the session's prompts from the local transcript before its
/// session-end, so the summary page and handoff see them. Best effort: a
/// checkout outside the capture allowlist sends none, and any failure is a
/// warning, leaving the session-end exactly as before.
async fn replay_prompts(
    config: &Config,
    endpoint: &ServerEndpoint,
    workspace: &str,
    project: &str,
    cwd: &str,
    session_id: &str,
) {
    let i18n = &config.i18n;
    if !super::hook::admits_capture_at(&config.data_dir, Path::new(cwd)) {
        return;
    }
    // Current hooks capture each prompt live from the conversation's
    // transcript; replaying `history.jsonl` too would store them twice.
    if super::hook::antigravity_transcript_prompts_captured(&config.data_dir, session_id) {
        return;
    }
    let Some(home) = super::run::native_home(config) else {
        eprintln!(
            "{}",
            crate::localization::format(
                i18n,
                "cli-finalize-session-ai-memory-no-home-directory-session-is-finalized-without-its-prompts",
                &[(
                    "value0",
                    super::run::display_session_id(session_id).to_string()
                )]
            )
        );
        return;
    };
    if let Err(error) = super::backfill::replay_session_prompts(
        endpoint,
        workspace,
        project,
        &home,
        Path::new(cwd),
        ManagedHarness::Antigravity,
        session_id,
    )
    .await
    {
        eprintln!(
            "{}",
            crate::localization::format(
                i18n,
                "cli-finalize-session-ai-memory-could-not-replay-the-prompts-of-session-error-finalizing-without-t",
                &[
                    (
                        "value0",
                        super::run::display_session_id(session_id).to_string()
                    ),
                    ("value1", format!("{:#}", error))
                ]
            )
        );
    }
}

/// List open sessions for the scope + agent via the server. An unknown
/// workspace/project fails closed server-side with a 404; that maps to
/// "nothing to finalize" here, matching the previous direct-DB behavior
/// for a missing scope.
// Eight arguments is the full request shape (scope + agent + the four
// selection flags + exact id); cf. `post_session_end_batch` below.
#[allow(clippy::too_many_arguments)]
async fn fetch_open_sessions(
    endpoint: &ServerEndpoint,
    workspace: &str,
    project: &str,
    agent: AgentKind,
    all: bool,
    all_owners: bool,
    session_id: Option<SessionId>,
    include_ended: bool,
) -> Result<Vec<OpenSessionEntry>> {
    let all = if all { "true" } else { "false" };
    let all_owners = if all_owners { "true" } else { "false" };
    let include_ended = if include_ended { "true" } else { "false" };
    let mut query = vec![
        ("workspace", workspace),
        ("project", project),
        ("agent", agent.as_str()),
        ("all", all),
        ("all_owners", all_owners),
        ("include_ended", include_ended),
    ];
    let session_id = session_id.map(|sid| sid.to_string());
    if let Some(sid) = session_id.as_deref() {
        query.push(("session_id", sid));
    }
    let result = match get_json::<OpenSessionsResponse>(endpoint, "/open-sessions", &query).await {
        Err(error) if is_missing_route(&error) => {
            get_json::<OpenSessionsResponse>(endpoint, "/admin/open-sessions", &query).await
        }
        result => result,
    };
    match result {
        Ok(response) => Ok(response.sessions),
        Err(e) => {
            if let Some(server_err) = e.downcast_ref::<ServerResponseError>()
                && server_err.status() == reqwest::StatusCode::NOT_FOUND
            {
                return Ok(Vec::new());
            }
            Err(e)
        }
    }
}

fn print_report(
    i18n: &ai_memory_core::i18n::Localizer,
    args: FinalizeSessionArgs,
    workspace: String,
    project: String,
    agent: AgentKind,
    finalized: Vec<String>,
) -> Result<()> {
    let report = FinalizeSessionReport {
        workspace,
        project,
        agent: agent.as_str().to_string(),
        finalized,
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if report.finalized.is_empty() {
        println!(
            "{}",
            crate::localization::format(
                i18n,
                "cli-finalize-session-no-open-sessions-matched",
                &[
                    ("value0", report.agent.to_string()),
                    ("value1", report.workspace.to_string()),
                    ("value2", report.project.to_string())
                ]
            )
        );
    } else {
        println!(
            "{}",
            crate::localization::format(
                i18n,
                "cli-finalize-session-finalized-session-s-for",
                &[
                    ("value0", format!("{}", report.finalized.len())),
                    ("value1", report.agent.to_string()),
                    ("value2", report.workspace.to_string()),
                    ("value3", report.project.to_string())
                ]
            )
        );
        for session_id in &report.finalized {
            println!("  - {}", terminal_text(session_id));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn post_session_end_batch(
    client: &reqwest::Client,
    endpoint: &ServerEndpoint,
    session: &OpenSessionEntry,
    fallback_cwd: &str,
    workspace: &str,
    project: &str,
    agent: AgentKind,
    all_owners: bool,
) -> Result<()> {
    let cwd = session.cwd.as_deref().unwrap_or(fallback_cwd);
    let hook_url = session_end_hook_url(endpoint, cwd, workspace, project, agent, all_owners)?;
    let batch_url = endpoint.build_url("/hook/batch");
    let items = [HookBatchItem {
        url: hook_url,
        body: SessionEndPayload {
            session_id: session.session_id.clone(),
            cwd,
        },
    }];
    let request = client.post(&batch_url).json(&items);
    let request = endpoint.authenticate(request);
    let response = request
        .send()
        .await
        .with_context(|| format!("posting synthetic session-end batch to {batch_url}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        bail!("server returned {status}: {}", terminal_body(&body));
    }
    let ack: HookBatchAck = response
        .json()
        .await
        .with_context(|| format!("parsing hook batch ack from {batch_url}"))?;
    if ack.accepted != 1 {
        bail!(
            "server accepted {} of 1 synthetic session-end events",
            ack.accepted
        );
    }
    // Batch acknowledgements also count terminal drops. Use the reported
    // outcome when available and keep accepting the count-only legacy reply.
    if let Some(results) = ack.results {
        let [HookBatchResult { index: 0, outcome }] = results.as_slice() else {
            bail!("invalid hook batch result for the synthetic session-end");
        };
        if !matches!(
            outcome.as_str(),
            "stored" | "replayed" | "resumed" | "ignored_end"
        ) {
            bail!(
                "server refused the synthetic session-end ({})",
                terminal_text(outcome)
            );
        }
    }
    Ok(())
}

fn session_end_hook_url(
    endpoint: &ServerEndpoint,
    cwd: &str,
    workspace: &str,
    project: &str,
    agent: AgentKind,
    all_owners: bool,
) -> Result<String> {
    let mut url = reqwest::Url::parse(&endpoint.build_url("/hook"))
        .context("building synthetic session-end hook URL")?;
    url.query_pairs_mut()
        .append_pair("event", "session-end")
        .append_pair("agent", agent.as_str())
        .append_pair("cwd", cwd)
        .append_pair("workspace", workspace)
        .append_pair("project", project);
    if all_owners {
        url.query_pairs_mut().append_pair("all_owners", "true");
    }
    Ok(url.into())
}

fn effective_cwd(config: &Config) -> Result<String> {
    if let Some(host_cwd) = config.runtime_env.host_cwd()
        && !host_cwd.trim().is_empty()
    {
        return Ok(host_cwd.to_string());
    }
    Ok(std::env::current_dir()
        .context("getting CWD for synthetic session-end")?
        .to_string_lossy()
        .into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_memory_core::{NewSession, SessionId};
    use ai_memory_store::Store;
    use tempfile::TempDir;

    #[test]
    fn only_own_antigravity_sessions_replay_prompts() {
        assert!(replays_prompts(AgentKind::AntigravityCli, false));
        assert!(
            !replays_prompts(AgentKind::AntigravityCli, true),
            "other owners' prompts are not in this machine's history"
        );
        for agent in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::OpenCode] {
            assert!(
                !replays_prompts(agent, false),
                "{agent:?} captures prompts live"
            );
        }
    }

    #[tokio::test]
    async fn selects_latest_scoped_session_for_requested_agent_by_default() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default".to_string())
            .await
            .unwrap();
        let target = store
            .writer
            .get_or_create_project(ws, "target".to_string(), None)
            .await
            .unwrap();
        let other_project = store
            .writer
            .get_or_create_project(ws, "other".to_string(), None)
            .await
            .unwrap();
        let older = SessionId::new();
        let latest = SessionId::new();
        let other_agent = SessionId::new();
        let other_scope = SessionId::new();
        for (id, project_id, agent) in [
            (older, target, AgentKind::AntigravityCli),
            (other_agent, target, AgentKind::Codex),
            (other_scope, other_project, AgentKind::AntigravityCli),
            (latest, target, AgentKind::AntigravityCli),
        ] {
            store
                .writer
                .begin_session(NewSession {
                    occurred_at: None,
                    id,
                    workspace_id: ws,
                    project_id,
                    agent_kind: agent,
                    cwd: Some(std::path::PathBuf::from("/tmp/target")),
                    actor_user: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
        }

        let selected = store
            .reader
            .open_sessions_for_scope_agent(
                ws,
                target,
                AgentKind::AntigravityCli,
                ai_memory_core::OwnerFilter::Any,
                Some(1),
            )
            .await
            .unwrap();

        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].session_id, latest);
    }

    /// Regression for the race a blind wrapper hits when several terminal
    /// tabs each run Kiro CLI against the same repo: two sessions for the
    /// same agent+scope are open at once (`older` started first, `latest`
    /// started after — e.g. opened in a second tab while the first was
    /// still running). Targeting `older` by its exact id must return only
    /// `older`, never falling back to "the newest open one" and closing
    /// out the still-active `latest` session instead.
    #[tokio::test]
    async fn exact_session_id_targets_that_session_even_with_a_newer_one_open() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default".to_string())
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "target".to_string(), None)
            .await
            .unwrap();
        let older = SessionId::new();
        let latest = SessionId::new();
        for id in [older, latest] {
            store
                .writer
                .begin_session(NewSession {
                    occurred_at: None,
                    id,
                    workspace_id: ws,
                    project_id: proj,
                    agent_kind: AgentKind::KiroCli,
                    cwd: Some(std::path::PathBuf::from("/tmp/target")),
                    actor_user: None,
                    origin: None,
                    lineage: None,
                })
                .await
                .unwrap();
        }

        let selected = store
            .reader
            .open_session_for_scope_agent_by_id(
                ws,
                proj,
                AgentKind::KiroCli,
                ai_memory_core::OwnerFilter::Any,
                older,
                false,
            )
            .await
            .unwrap();

        assert_eq!(
            selected.map(|session| session.session_id),
            Some(older),
            "must target the requested session, not the newest open one"
        );

        // The other, still-open session must be untouched and independently
        // discoverable — proving the exact-id filter didn't just narrow the
        // default query, it left the sibling session alone.
        let still_open = store
            .reader
            .open_session_for_scope_agent_by_id(
                ws,
                proj,
                AgentKind::KiroCli,
                ai_memory_core::OwnerFilter::Any,
                latest,
                false,
            )
            .await
            .unwrap();
        assert_eq!(still_open.map(|session| session.session_id), Some(latest));
    }

    /// Regression for the Antigravity manual-finalize gap: after a first
    /// `finalize-session` closes the session, the conversation may continue
    /// and land new observations under the same id. The default discovery
    /// must keep excluding the ended session (closing something already
    /// closed stays a silent no-op), while the `--reopen` lookup
    /// (`include_ended = true`) must find it so a second finalize re-runs
    /// the session-end path.
    #[tokio::test]
    async fn ended_session_matches_only_with_include_ended() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default".to_string())
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "target".to_string(), None)
            .await
            .unwrap();
        let ended = SessionId::new();
        store
            .writer
            .begin_session(NewSession {
                id: ended,
                workspace_id: ws,
                project_id: proj,
                agent_kind: AgentKind::AntigravityCli,
                cwd: Some(std::path::PathBuf::from("/tmp/target")),
                actor_user: None,

                occurred_at: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        store.writer.end_session(ended, None).await.unwrap();

        let default_lookup = store
            .reader
            .open_session_for_scope_agent_by_id(
                ws,
                proj,
                AgentKind::AntigravityCli,
                ai_memory_core::OwnerFilter::Any,
                ended,
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            default_lookup.map(|session| session.session_id),
            None,
            "an ended session must stay invisible to the default finalize discovery"
        );

        let reopen_lookup = store
            .reader
            .open_session_for_scope_agent_by_id(
                ws,
                proj,
                AgentKind::AntigravityCli,
                ai_memory_core::OwnerFilter::Any,
                ended,
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            reopen_lookup.map(|session| session.session_id),
            Some(ended),
            "--reopen must reach the ended session for a second finalize"
        );
    }

    #[test]
    fn synthetic_end_url_propagates_all_owners_once_when_requested() {
        let endpoint =
            ServerEndpoint::from_pair(Some("http://127.0.0.1:49374/base".to_string()), None);
        let url = session_end_hook_url(
            &endpoint,
            "/tmp/project",
            "default",
            "project",
            AgentKind::AntigravityCli,
            true,
        )
        .unwrap();
        let parsed = reqwest::Url::parse(&url).unwrap();
        let query: Vec<_> = parsed.query_pairs().into_owned().collect();

        assert_eq!(parsed.path(), "/base/hook");
        assert_eq!(
            query,
            vec![
                ("event".to_string(), "session-end".to_string()),
                ("agent".to_string(), "antigravity-cli".to_string()),
                ("cwd".to_string(), "/tmp/project".to_string()),
                ("workspace".to_string(), "default".to_string()),
                ("project".to_string(), "project".to_string()),
                ("all_owners".to_string(), "true".to_string()),
            ]
        );
    }

    #[test]
    fn synthetic_end_url_omits_all_owners_when_not_requested() {
        let endpoint =
            ServerEndpoint::from_pair(Some("http://127.0.0.1:49374/base".to_string()), None);
        let url = session_end_hook_url(
            &endpoint,
            "/tmp/project",
            "default",
            "project",
            AgentKind::AntigravityCli,
            false,
        )
        .unwrap();
        let parsed = reqwest::Url::parse(&url).unwrap();
        let query: Vec<_> = parsed.query_pairs().into_owned().collect();

        assert_eq!(parsed.path(), "/base/hook");
        assert_eq!(
            query,
            vec![
                ("event".to_string(), "session-end".to_string()),
                ("agent".to_string(), "antigravity-cli".to_string()),
                ("cwd".to_string(), "/tmp/project".to_string()),
                ("workspace".to_string(), "default".to_string()),
                ("project".to_string(), "project".to_string()),
            ]
        );
    }

    fn finalize_args(workspace: Option<&str>, project: Option<&str>) -> FinalizeSessionArgs {
        FinalizeSessionArgs {
            agent: AgentKind::AntigravityCli,
            workspace: workspace.map(Into::into),
            project: project.map(Into::into),
            all_owners: false,
            all: false,
            session_id: None,
            reopen: false,
            json: false,
        }
    }

    #[tokio::test]
    async fn finalize_retires_only_the_acknowledged_fallback_session() {
        use std::collections::HashMap;
        use std::fs;

        use axum::extract::Query;
        use axum::response::IntoResponse as _;
        use axum::routing::{get, post};
        use axum::{Json, Router};
        use serde_json::{Value, json};

        let temp = TempDir::new().unwrap();
        let fallback = temp.path().join("hook-state/zcode-session-id");
        let retired = fallback.with_extension("retired");
        fs::create_dir(fallback.parent().unwrap()).unwrap();
        let older = SessionId::new();
        let active = SessionId::new();
        let refused = SessionId::new();
        let dropped = SessionId::new();

        let app = Router::new()
            .route(
                "/admin/open-sessions",
                get(
                    move |Query(query): Query<HashMap<String, String>>| async move {
                        let sessions = if query["all"] == "true" {
                            vec![
                                json!({"session_id": active}),
                                json!({"session_id": refused}),
                            ]
                        } else {
                            vec![json!({"session_id": query["session_id"]})]
                        };
                        Json(json!({"sessions": sessions}))
                    },
                ),
            )
            .route(
                "/hook/batch",
                post(move |Json(items): Json<Vec<Value>>| async move {
                    let session = &items[0]["body"]["session_id"];
                    if *session == refused.to_string() {
                        axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response()
                    } else if *session == dropped.to_string() {
                        Json(json!({
                            "accepted": 1,
                            "results": [{"index": 0, "outcome": "dropped_policy"}]
                        }))
                        .into_response()
                    } else if *session == active.to_string() {
                        Json(json!({
                            "accepted": 1,
                            "results": [{"index": 0, "outcome": "stored"}]
                        }))
                        .into_response()
                    } else {
                        Json(json!({"accepted": 1})).into_response()
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = Config {
            data_dir: temp.path().to_path_buf(),
            server_url,
            ..Config::default()
        };
        let mut args = finalize_args(Some("workspace"), Some("project"));
        args.agent = AgentKind::Zcode;
        args.session_id = Some(older);

        fs::write(&fallback, active.to_string()).unwrap();
        let (_, _, finalized) = finalize(&config, &args).await.unwrap();
        assert_eq!(finalized, vec![older.to_string()]);
        assert_eq!(fs::read_to_string(&fallback).unwrap(), active.to_string());
        assert!(!retired.exists());

        fs::write(&fallback, refused.to_string()).unwrap();
        args.session_id = Some(refused);
        let error = finalize(&config, &args).await.unwrap_err();
        assert!(error.to_string().contains("503"), "{error:#}");
        assert_eq!(fs::read_to_string(&fallback).unwrap(), refused.to_string());
        assert!(!retired.exists());

        fs::write(&fallback, dropped.to_string()).unwrap();
        args.session_id = Some(dropped);
        let result = finalize(&config, &args).await;
        assert_eq!(
            fs::read_to_string(&fallback).expect("a discarded end must keep the fallback ID"),
            dropped.to_string()
        );
        let error = result.unwrap_err();
        assert!(error.to_string().contains("dropped_policy"), "{error:#}");
        assert!(!retired.exists());

        fs::write(&fallback, active.to_string()).unwrap();
        args.session_id = None;
        args.all = true;
        let error = finalize(&config, &args).await.unwrap_err();
        assert!(error.to_string().contains("503"), "{error:#}");
        assert_eq!(fs::read_to_string(&retired).unwrap(), active.to_string());

        server.abort();
    }

    #[tokio::test]
    async fn an_empty_workspace_is_refused_before_server_or_scope_work() {
        for empty in ["", " \t "] {
            let error = finalize(&Config::default(), &finalize_args(Some(empty), None))
                .await
                .unwrap_err();
            assert!(
                error.to_string().contains("--workspace was passed empty"),
                "unexpected error: {error}"
            );
        }
    }

    #[tokio::test]
    async fn an_empty_project_is_refused_before_server_or_scope_work() {
        for empty in ["", " \t "] {
            let error = finalize(&Config::default(), &finalize_args(None, Some(empty)))
                .await
                .unwrap_err();
            assert!(
                error.to_string().contains("--project was passed empty"),
                "unexpected error: {error}"
            );
        }
    }

    async fn serve_mock(app: axum::Router) -> (ServerEndpoint, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = ServerEndpoint::from_pair(
            Some(format!("http://{}", listener.local_addr().unwrap())),
            None,
        );
        let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (endpoint, handle)
    }

    #[tokio::test]
    async fn fetch_open_sessions_uses_user_route_first() {
        use axum::routing::get;
        use axum::{Json, Router};
        use serde_json::json;

        let expected = SessionId::new();
        let (endpoint, handle) = serve_mock(
            Router::new()
                .route(
                    "/open-sessions",
                    get(move || async move {
                        Json(json!({
                            "sessions": [{"session_id": expected, "cwd": "/tmp/work"}]
                        }))
                    }),
                )
                .route(
                    "/admin/open-sessions",
                    get(|| async {
                        panic!("must not hit /admin/open-sessions when /open-sessions exists")
                            as axum::http::StatusCode
                    }),
                ),
        )
        .await;

        let sessions = fetch_open_sessions(
            &endpoint,
            "default",
            "project",
            AgentKind::AntigravityCli,
            false,
            false,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, expected.to_string());
        handle.abort();
    }

    #[tokio::test]
    async fn fetch_open_sessions_falls_back_to_admin_only_on_missing_route() {
        use axum::http::StatusCode;
        use axum::routing::get;
        use axum::{Json, Router};
        use serde_json::json;

        // Older server without /open-sessions (bare 404) falls back to /admin/open-sessions.
        let legacy = SessionId::new();
        let (endpoint, handle) = serve_mock(Router::new().route(
            "/admin/open-sessions",
            get(move || async move {
                Json(json!({ "sessions": [{"session_id": legacy, "cwd": null}] }))
            }),
        ))
        .await;
        let sessions = fetch_open_sessions(
            &endpoint,
            "default",
            "project",
            AgentKind::AntigravityCli,
            false,
            false,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, legacy.to_string());
        handle.abort();

        // A JSON 404 (unknown project) does not fall back and yields an empty list.
        let (endpoint, handle) = serve_mock(
            Router::new()
                .route(
                    "/open-sessions",
                    get(|| async {
                        (
                            StatusCode::NOT_FOUND,
                            Json(json!({ "error": "project not found" })),
                        )
                    }),
                )
                .route(
                    "/admin/open-sessions",
                    get(|| async {
                        panic!("a JSON 404 must not fall back to /admin/open-sessions")
                            as StatusCode
                    }),
                ),
        )
        .await;
        let sessions = fetch_open_sessions(
            &endpoint,
            "default",
            "ghost",
            AgentKind::AntigravityCli,
            false,
            false,
            None,
            false,
        )
        .await
        .unwrap();
        assert!(sessions.is_empty());
        handle.abort();

        // A 403 refusal on /open-sessions surfaces directly without falling back.
        let (endpoint, handle) = serve_mock(
            Router::new()
                .route(
                    "/open-sessions",
                    get(|| async {
                        (
                            StatusCode::FORBIDDEN,
                            Json(json!({ "error": "admin operation is root-only in multi-user mode" })),
                        )
                    }),
                )
                .route(
                    "/admin/open-sessions",
                    get(|| async {
                        panic!("a 403 refusal must not fall back to /admin/open-sessions")
                            as StatusCode
                    }),
                ),
        )
        .await;
        let error = fetch_open_sessions(
            &endpoint,
            "default",
            "project",
            AgentKind::AntigravityCli,
            false,
            true,
            None,
            false,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("403"),
            "expected 403 refusal, got: {error:#}"
        );
        handle.abort();
    }
}
