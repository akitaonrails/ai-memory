//! `ai-memory lint` — thin HTTP client for the M8 lint pass.

use std::path::PathBuf;

use ai_memory_consolidate::{CodeStaleDrift, has_git_repository, inspect_source_files_in_repo};
use ai_memory_mcp::admin::MAX_CLIENT_CODE_STALE;
use ai_memory_store::PageWithSourceFiles;
use anyhow::{Result, bail};
use serde::Serialize;

use crate::cli::LintArgs;
use crate::config::Config;
use crate::http_client::{ServerEndpoint, ServerResponseError, get_json, post_json};

/// Request sent to `POST /admin/lint`.
#[derive(Serialize)]
struct LintRequest {
    workspace: String,
    project: String,
    dry_run: bool,
    no_llm: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    code_stale: Vec<CodeStaleDrift>,
}

fn is_not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ServerResponseError>()
        .is_some_and(|resp| resp.status() == reqwest::StatusCode::NOT_FOUND)
}

/// Run the `lint` subcommand.
///
/// # Errors
/// Returns an error if an explicit `--repo` is not inside a git repository,
/// the server is unreachable, or it returns a non-2xx response.
pub async fn run(config: &Config, args: LintArgs) -> Result<()> {
    let i18n = &config.i18n;
    let (endpoint, workspace, project, repo_root): (
        ServerEndpoint,
        String,
        String,
        Option<PathBuf>,
    ) = if let Some(repo_dir) = args.repo {
        super::refuse_empty_explicit(args.workspace.as_deref(), "--workspace")?;
        super::refuse_empty_explicit(args.project.as_deref(), "--project")?;
        if !has_git_repository(&repo_dir) {
            bail!(
                "{}",
                crate::localization::format(
                    i18n,
                    "cli-check-diff-not-a-git-repository",
                    &[("value0", format!("{}", repo_dir.display()))]
                )
            );
        }
        let endpoint = ServerEndpoint::for_checkout_at(config, &repo_dir).await?;
        let (workspace, project) = super::resolve_scope_for_path_with_explicit(
            config,
            &repo_dir,
            args.workspace.as_deref(),
            args.project.as_deref(),
        )?;
        (endpoint, workspace, project, Some(repo_dir))
    } else {
        let endpoint = ServerEndpoint::for_checkout(config).await?;
        let (workspace, project) =
            super::resolve_scope(config, args.workspace.as_deref(), args.project.as_deref())?;
        let discovered = std::env::current_dir()
            .ok()
            .filter(|cwd| has_git_repository(cwd));
        (endpoint, workspace, project, discovered)
    };

    let code_stale = if let Some(repo_root) = repo_root {
        match get_json::<Vec<PageWithSourceFiles>>(
            &endpoint,
            "/api/v1/source-files",
            &[
                ("workspace", workspace.as_str()),
                ("project", project.as_str()),
            ],
        )
        .await
        {
            Ok(pages) => {
                let mut drifts = inspect_source_files_in_repo(&repo_root, &pages);
                drifts.truncate(MAX_CLIENT_CODE_STALE);
                drifts
            }
            // Older servers, servers running without `--enable-api`/`--enable-web`,
            // or a missing scope (which `/admin/lint` below reports) degrade cleanly.
            Err(err) if is_not_found(&err) => Vec::new(),
            Err(err) => return Err(err),
        }
    } else {
        Vec::new()
    };

    let report: serde_json::Value = post_json(
        &endpoint,
        "/admin/lint",
        &LintRequest {
            workspace,
            project,
            dry_run: args.dry_run,
            no_llm: args.no_llm,
            code_stale,
        },
    )
    .await?;
    crate::terminal::outln!("{}", serde_json::to_string_pretty(&report)?)?;
    Ok(())
}
