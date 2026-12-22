//! `ai-memory rename-project` — thin HTTP client for project rename.

use anyhow::{Context, Result};

use super::show::terminal_text;
use crate::cli::RenameProjectArgs;
use crate::config::Config;
use crate::http_client::{ServerEndpoint, post_json};

/// Run the `rename-project` subcommand.
///
/// Resolves the current project name (auto-derived from the git repo root
/// when `--from` is omitted) -- or, when `--project-id` is given, skips name
/// resolution and renames that id directly, which is the only way to reach a
/// legacy row whose name is shadowed by another project's `legacy_name` --
/// sends the rename request to the server, then prints a human-readable
/// confirmation line.
///
/// # Errors
/// Returns an error when the server is unreachable or returns a non-2xx
/// response (e.g. 404 workspace/project not found, 422 name taken or invalid).
pub async fn run(config: &Config, args: RenameProjectArgs) -> Result<()> {
    let i18n = &config.i18n;
    super::refuse_empty_explicit(args.workspace.as_deref(), "--workspace")?;
    super::refuse_empty_explicit(args.from.as_deref(), "--from")?;
    super::refuse_empty_explicit(args.project_id.as_deref(), "--project-id")?;
    super::refuse_empty_explicit(Some(args.to.as_str()), "--to")?;
    let endpoint = ServerEndpoint::for_checkout(config).await?;
    // Rename happens inside one workspace, so the marker resolves it the same
    // way it does for every other command. `--to` stays literal: it names the
    // new project, it does not select a scope.
    let (workspace, from, project_id) = match args.project_id {
        Some(id) => (
            super::resolve_workspace(config, args.workspace.as_deref())?,
            None,
            Some(id),
        ),
        None => {
            let (ws, from) =
                super::resolve_scope(config, args.workspace.as_deref(), args.from.as_deref())?;
            (ws, Some(from), None)
        }
    };
    let requested = from
        .clone()
        .or_else(|| project_id.clone())
        .context(i18n.text("cli-rename-project-one-of-from-or-project-id-is-required"))?;
    let body = serde_json::json!({
        "workspace": workspace,
        "from": from,
        "project_id": project_id,
        "to": args.to,
    });
    let summary: serde_json::Value = post_json(&endpoint, "/admin/rename-project", &body).await?;
    let pages = summary["pages"].as_u64().unwrap_or(0);
    let old_name = renamed_from(&summary, requested);
    if let Some(warning) = summary["manifest_warning"].as_str() {
        eprintln!(
            "{}",
            i18n.format(
                "cli-move-project-ai-memory-warning-warning",
                &[("value0", terminal_text(warning))]
            )
        );
    }
    let renamed_id = renamed_project_id(&summary, project_id);
    if let Err(error) = super::project_registry::rename_project(
        config,
        &endpoint,
        &workspace,
        &old_name,
        args.to.trim(),
        renamed_id.as_deref(),
    ) {
        eprintln!(
            "{}",
            crate::localization::format(
                i18n,
                "cli-rename-project-ai-memory-project-renamed-but-the-client-local-checkout-link-could-not-be-up",
                &[("value0", format!("{:#}", error))]
            )
        );
    }
    println!(
        "{}",
        crate::localization::format(
            i18n,
            "cli-rename-project-renamed-pages-now-under-the-new-name",
            &[
                ("value0", workspace.to_string()),
                ("value1", terminal_text(&old_name)),
                ("value2", workspace.to_string()),
                ("value3", args.to.to_string()),
                ("value4", format!("{}", pages))
            ]
        )
    );
    Ok(())
}

/// The renamed project's old name as the server resolved it, the only way to
/// learn the name behind `--project-id`; the client-local checkout link is
/// keyed by that name.
fn renamed_from(summary: &serde_json::Value, requested: String) -> String {
    summary["from"].as_str().map_or(requested, str::to_owned)
}

/// The renamed project's id: the server's answer, else the one the caller
/// passed. Older servers omit it, and the registry then matches by name.
fn renamed_project_id(summary: &serde_json::Value, requested: Option<String>) -> Option<String> {
    summary["project_id"]
        .as_str()
        .map(str::to_owned)
        .or(requested)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_servers_project_id_wins_over_the_requested_one() {
        let summary = serde_json::json!({ "project_id": "from-server" });
        assert_eq!(
            renamed_project_id(&summary, Some("requested".into())).as_deref(),
            Some("from-server")
        );
        assert_eq!(
            renamed_project_id(&serde_json::json!({}), Some("requested".into())).as_deref(),
            Some("requested")
        );
        assert_eq!(renamed_project_id(&serde_json::json!({}), None), None);
    }

    #[test]
    fn a_rename_by_id_rekeys_the_link_under_the_resolved_name() {
        let id = "0193e7a1-0000-7000-8000-000000000001".to_owned();
        let summary = serde_json::json!({ "from": "api", "to": "api-v2" });
        assert_eq!(renamed_from(&summary, id.clone()), "api");
        assert_eq!(renamed_from(&serde_json::json!({}), id.clone()), id);
    }

    fn test_args() -> RenameProjectArgs {
        RenameProjectArgs {
            workspace: None,
            from: Some("old".into()),
            project_id: None,
            to: "new".into(),
        }
    }

    #[tokio::test]
    async fn continue_follows_a_renamed_project_in_the_same_checkout() {
        use crate::commands::{continue_session, project_registry};

        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("old");
        std::fs::create_dir(&checkout).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&checkout)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .unwrap()
                .success()
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/admin/rename-project",
            axum::routing::post(|| async {
                axum::Json(serde_json::json!({"from": "old", "to": "new", "pages": 1}))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = Config {
            data_dir: tmp.path().join("data"),
            server_url: url.clone(),
            runtime_env: crate::config::RuntimeEnv::for_checkout_tests(
                checkout.to_string_lossy(),
                tmp.path().to_string_lossy(),
                Some(&url),
                true,
            ),
            ..Config::default()
        };
        let endpoint = ServerEndpoint::from_pair(Some(url), None);
        let scope = ai_memory_core::ManagedProjectScope {
            workspace_id: ai_memory_core::WorkspaceId::new(),
            project_id: ai_memory_core::ProjectId::new(),
            workspace: "default".into(),
            project: "old".into(),
        };
        let fingerprints =
            ai_memory_workstream::inspect_repository_fingerprints(&checkout).unwrap();
        project_registry::record_project_binding(
            &config,
            &endpoint,
            "old",
            &checkout,
            &scope,
            &fingerprints,
        )
        .unwrap();
        project_registry::record_prepared_checkout(&config, &endpoint, "default", "old", &checkout)
            .unwrap();

        run(&config, test_args()).await.unwrap();
        server.abort();

        // The checkout still derives `old`. Both the resume guard and the
        // subsequent lookup by the new link name must reach the same ID.
        let links = project_registry::links_for_server(&config, &endpoint).unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].project, "new");
        let path = continue_session::resolve_target(&config, &links[0]).unwrap();
        assert_eq!(path, checkout.canonicalize().unwrap());
        let bound = project_registry::project_binding(&config, &endpoint, "default", "new", &path)
            .unwrap()
            .unwrap();
        assert_eq!(bound.project_id, scope.project_id);
    }

    #[tokio::test]
    async fn an_empty_to_flag_is_refused_before_any_request() {
        let config = Config::default();
        let mut a = test_args();
        a.to = "   ".into();
        let error = run(&config, a).await.unwrap_err();
        assert!(
            error.to_string().contains("--to was passed empty"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn an_empty_from_flag_is_refused_before_any_request() {
        let config = Config::default();
        let mut a = test_args();
        a.from = Some("".into());
        let error = run(&config, a).await.unwrap_err();
        assert!(
            error.to_string().contains("--from was passed empty"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn an_empty_workspace_flag_is_refused_before_any_request() {
        let config = Config::default();
        let mut a = test_args();
        a.workspace = Some("  ".into());
        let error = run(&config, a).await.unwrap_err();
        assert!(
            error.to_string().contains("--workspace was passed empty"),
            "unexpected error: {error}"
        );
    }
}
