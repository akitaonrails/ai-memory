//! `ai-memory` CLI library.
//!
//! Holds everything the `ai-memory` binary does. `main.rs` is a shim over
//! [`run`], so this logic lives in a lib target rather than a bin target:
//! unit tests compile into a reusable rlib, integration tests can link it
//! directly instead of shelling out to the executable, and `--lib` runs skip
//! building the binary entirely.
//!
//! Loads configuration once at startup, initialises tracing, then dispatches
//! to the requested subcommand. Domain crates take `&Config` by reference;
//! there is no global state, no `lazy_static`, no second config-read path
//! (lesson from agentmemory #456 / #469).

#![doc(html_no_source)]

use std::sync::Arc;

use anyhow::Result;
use tracing::info;

mod auth_bearer;
mod cli;
mod commands;
mod config;
mod http_client;
mod install_layout;
mod local_auth;
mod localization;
mod logging;
mod marker;
mod process_guard;
mod proxy_env;
pub mod runtime_bounds;
pub mod runtime_flavor;
mod server_profiles;
mod terminal;

use cli::{Cli, Command};
use config::Config;

/// Parses argv, loads config, and dispatches to the requested subcommand.
///
/// Returns the subcommand's result. Commands that carry a non-zero process
/// exit code call [`std::process::exit`] directly rather than encoding it in
/// the return type.
pub async fn run() -> Result<()> {
    let runtime_env = config::RuntimeEnv::from_process();
    let cli = cli::parse_process(&runtime_env);
    let mut active_language = cli
        .language
        .or_else(|| {
            runtime_env
                .var_os("AI_MEMORY_LANGUAGE")
                .as_deref()
                .and_then(|value| value.to_str())
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or_default();
    dispatch(cli, runtime_env, &mut active_language)
        .await
        .map_err(|error| localization::localize_failure(error, active_language))
}

/// The text to print for an error [`run`] returned.
pub fn failure_report(error: &anyhow::Error) -> String {
    localization::failure_report(error)
}

async fn dispatch(
    cli: Cli,
    runtime_env: config::RuntimeEnv,
    active_language: &mut ai_memory_core::i18n::Language,
) -> Result<()> {
    let Cli {
        language,
        data_dir,
        config: config_path,
        command,
    } = cli;

    // Hooks fire on every tool call: they must be cheap and must emit ONLY
    // their JSON object to stdout. Short-circuit before config load and
    // tracing init (added latency + possible stdout noise). The hook reads
    // its server URL + token from flags; it only needs the data-dir to locate
    // a stored OIDC token when no explicit `--auth-token` is given, so we pass
    // the bare path rather than loading the full config.
    let command = match command {
        Command::Hook(args) => return commands::hook::run(data_dir, args).await,
        Command::HookDrain(_args) => return commands::hook::run_drain(data_dir).await,
        // Completions are pure text derived from the command tree. Emitting
        // them must not require a loadable config or an initialised data dir
        // (they are typically generated before `init`, or in a packaging
        // step), and tracing must not get the chance to interleave anything
        // into the script on stdout.
        Command::Completions(args) => return commands::completions::run(args),
        // Pure rendering of embedded templates: no config, no data dir.
        Command::RenderPlugins(args) => return commands::render_plugins::run(args),
        // Operates strictly on the supplied `--config-dir` profile without
        // loading server config, opening a data dir, or initializing tracing.
        Command::DisconnectProfile(args) => return commands::disconnect_profile::run(args),
        other => other,
    };

    let startup_language = *active_language;
    let mut config = Config::load_with_runtime_env(config_path.as_deref(), data_dir, runtime_env)
        .map_err(|error| {
        if startup_language == ai_memory_core::i18n::Language::English {
            error
        } else {
            error.context(
                ai_memory_core::i18n::Localizer::new(startup_language)
                    .text("cli-config-load-failed"),
            )
        }
    })?;
    if let Some(language) = language {
        config.language = language;
        config.i18n = ai_memory_core::i18n::Localizer::new(language);
    }
    *active_language = config.language;
    let config = Arc::new(config);
    // A local liveness probe must not create log files or resolve credentials
    // before its request deadline starts. It needs only the loaded bind and
    // base path, so dispatch it before the common logging and proxy setup.
    let command = match command {
        Command::Healthcheck(args) => return commands::healthcheck::run(&config, args).await,
        other => other,
    };
    // Only the long-running server warns when file logging degrades (an
    // operator wants to know persistent logs moved); one-shot client
    // commands degrade silently: their file logs are irrelevant and the
    // warning read like the command itself had a problem.
    let degrade_warnings = if matches!(command, Command::Serve(_)) {
        logging::DegradeWarnings::Loud
    } else {
        logging::DegradeWarnings::Quiet
    };
    let _logging_guard = logging::init(&config, degrade_warnings)?;

    info!(
        version = env!("CARGO_PKG_VERSION"),
        server_url = %http_client::display_url(&config.server_url),
        data_dir = %commands::path_util::display_path(&config.data_dir),
        bind = %config.bind,
        "ai-memory starting",
    );
    // The bridge only talks to the local server with proxies disabled, and an
    // MCP client would surface these warnings on every session start.
    if !matches!(command, Command::McpBridge(_)) {
        proxy_env::warn_unusable(&config.runtime_env);
        config.log_load_warnings();
    }

    match command {
        Command::Init(args) => commands::init::run(&config, args, config_path.as_deref()),
        Command::Setup(args) => commands::setup::run(&config, args, config_path.as_deref()).await,
        Command::ServiceHost(args) => {
            commands::service_host::run(&config, args, config_path.as_deref()).await
        }
        Command::Status(args) => commands::status::run(&config, args).await,
        // `Healthcheck` is handled in the fast-path above (before logging).
        Command::Healthcheck(args) => commands::healthcheck::run(&config, args).await,
        Command::ListProjects(args) => commands::list_projects::run(&config, args).await,
        Command::Doctor(args) => commands::doctor::run(&config, args).await,
        Command::Backfill(args) => commands::backfill::run(&config, args).await,
        Command::RepairBackfillTimestamps(args) => {
            commands::repair_backfill_timestamps::run(&config, args).await
        }
        Command::Run(args) => {
            let exit_code = commands::run::run(&config, args).await?;
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
            Ok(())
        }
        Command::Show(args) => {
            let exit_code = commands::show::run(&config, args).await?;
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
            Ok(())
        }
        Command::Continue(args) => {
            let exit_code = commands::continue_session::run(&config, args).await?;
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
            Ok(())
        }
        Command::Resume(args) => {
            let exit_code = commands::resume::run(&config, args).await?;
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
            Ok(())
        }
        Command::Handoffs(args) => commands::handoffs::run(&config, args).await,
        Command::Message(args) => commands::message::run(&config, args).await,
        Command::Workstreams(args) => commands::workstreams::run(&config, args).await,
        Command::RenameWorkstream(args) => commands::rename_workstream::run(&config, args).await,
        Command::WorkstreamSearch(args) => commands::workstream_search::run(&config, args).await,
        Command::AuditContamination(args) => {
            commands::audit_contamination::run(&config, args).await
        }
        Command::Search(args) => commands::search::run(&config, args).await,
        Command::Recent(args) => commands::recent::run(&config, args).await,
        Command::ReadPage(args) => commands::read_page::run(&config, args).await,
        Command::Call(args) => {
            let exit_code = commands::call::run(&config, args).await?;
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
            Ok(())
        }
        Command::WritePage(args) => commands::write_page::run(&config, args).await,
        Command::DeletePage(args) => commands::delete_page::run(&config, args).await,
        Command::Serve(args) => commands::serve::run(&config, args).await,
        Command::Reset(args) => commands::reset::run(&config, args),
        Command::Compact(args) => commands::compact::run(&config, args).await,
        Command::ReclaimLedgerVersions(args) => {
            commands::reclaim_ledger_versions::run(&config, args).await
        }
        Command::Redact(args) => {
            let exit_code = commands::redact::run(&config, args).await?;
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
            Ok(())
        }
        Command::Backup(args) => commands::backup::run(&config, args).await,
        Command::BackupAgents(args) => {
            let exit_code = commands::backup_agents::run(&config, args)?;
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
            Ok(())
        }
        Command::ExportOkf(args) => commands::export_okf::run(&config, args).await,
        Command::Restore(args) => {
            commands::restore::run(&config, args, config_path.as_deref()).await
        }
        Command::RestoreAgents(args) => commands::restore_agents::run(&config, args),
        Command::Reindex(args) => commands::reindex::run(&config, args).await,
        Command::InstallHooks(args) => commands::install_hooks::run(&config, args),
        // `Hook` is handled in the fast-path above (before config/tracing).
        Command::Hook(args) => commands::hook::run(Some(config.data_dir.clone()), args).await,
        // `HookDrain` is handled in the fast-path above (before config/tracing).
        Command::HookDrain(_args) => commands::hook::run_drain(Some(config.data_dir.clone())).await,
        Command::InstallMcp(args) => commands::install_mcp::run(&config, args),
        Command::McpBridge(args) => commands::mcp_bridge::run(&config, args).await,
        Command::Commit(args) => commands::commit::run(&config, args).await,
        Command::Checkpoints(args) => commands::checkpoints::run(&config, args).await,
        Command::RestorePage(args) => commands::restore_page::run(&config, args).await,
        Command::LlmTest(args) => commands::llm_test::run(&config, args).await,
        Command::ForgetSweep(args) => commands::forget_sweep::run(&config, args).await,
        Command::Lint(args) => commands::lint::run(&config, args).await,
        Command::CheckDiff(args) => commands::check_diff::run(&config, args).await,
        Command::Curator(args) => commands::curator::run(&config, args).await,
        Command::AutoImproveReport(args) => commands::auto_improve_report::run(&config, args).await,
        Command::AutoImprove(args) => commands::auto_improve::run(&config, args).await,
        Command::FinalizeSession(args) => commands::finalize_session::run(&config, args).await,
        Command::Recover(args) => {
            let exit_code = commands::recovery::run(&config, args).await?;
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
            Ok(())
        }
        Command::PendingWrites(args) => commands::pending_writes::run(&config, args).await,
        Command::Embed(args) => commands::embed::run(&config, args).await,
        Command::GenerateAuthToken(args) => commands::generate_auth_token::run(&config, args),
        Command::SetupAgent(args) => commands::setup_agent::run(&config, args),
        Command::Bootstrap(args) => commands::bootstrap::run(&config, args).await,
        Command::InstallInstructions(args) => commands::install_instructions::run(&config, args),
        Command::InstallSkills(args) => commands::install_skills::run(&config, args),
        Command::Reorg(args) => commands::reorg::run(&config, args).await,
        Command::PurgeProject(args) => commands::purge_project::run(&config, args).await,
        Command::PurgeSession(args) => commands::purge_session::run(&config, args).await,
        Command::ConsolidateBackfill(args) => {
            commands::backfill_session_summaries::consolidate(&config, args).await
        }
        Command::BackfillSessionSummaries(args) => {
            commands::backfill_session_summaries::run(&config, args).await
        }
        Command::RenameProject(args) => commands::rename_project::run(&config, args).await,
        Command::RepairSplit(args) => commands::repair_split::run(&config, args).await,
        Command::MoveProject(args) => commands::move_project::run(&config, args).await,
        Command::MergeProject(args) => commands::merge_project::run(&config, args).await,
        Command::MoveSession(args) => commands::move_session::run(&config, args).await,
        // `DisconnectProfile` is handled in the fast-path above (before config/tracing).
        Command::DisconnectProfile(args) => commands::disconnect_profile::run(args),
        Command::Uninstall(args) => commands::uninstall::run(&config, args),
        Command::Upgrade(args) => {
            commands::upgrade::run(&config, config_path.as_deref(), args).await
        }
        Command::UpgradeRefreshHooks => commands::upgrade::refresh_after_replace(&config),
        Command::Auth(args) => commands::auth::run(&config, args, config_path.as_deref()).await,
        Command::User(args) => commands::user::run(&config, args).await,
        Command::ApiKey(args) => commands::api_key::run(&config, args).await,
        Command::Project(args) => commands::project::run(&config, args).await,
        Command::Profile(args) => commands::profile::run(&config, args).await,
        Command::Server(args) => commands::server::run(&config, args),
        // `Completions` is handled in the fast-path above (before config/tracing).
        Command::Completions(args) => commands::completions::run(args),
        // `RenderPlugins` is handled in the fast-path above.
        Command::RenderPlugins(args) => commands::render_plugins::run(args),
    }
}
