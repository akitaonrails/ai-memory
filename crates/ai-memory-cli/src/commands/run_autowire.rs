//! Auto-install a harness's ai-memory hooks + MCP the first time it is launched
//! through `ai-memory run`.
//!
//! Managed launch is the recommended way to start a harness ("if in doubt, run
//! with ai-memory"), so it should be the path that makes capture *work* without
//! a separate manual `install-hooks` / `install-mcp` step. Motivating bug: a
//! user ran `ai-memory run kimi` and nothing was captured because the Kimi hooks
//! and MCP had never been installed.
//!
//! This runs at most once per (harness, binary version, install location): a
//! sentinel under `<data_dir>/autowire-state/` keeps the run hot-path fast on
//! every subsequent launch, keying on the version means an upgrade re-stages the
//! fresh hook bundle, and keying on where the hook and MCP configs resolve means
//! a second config home (another `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, ...) gets
//! its own first launch instead of being skipped. Those locations follow
//! `run --env` / `--env-file` first, then ai-memory's own environment. Both
//! installs are idempotent (they no-op when already up to date), and the whole
//! step is best-effort — a failure warns and the harness still launches. Opt out
//! with `run --no-autowire` or `AI_MEMORY_RUN_AUTOWIRE=false`.

use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use ai_memory_core::lower_hex;
use ai_memory_workstream::{ManagedHarness, OpenCodeDialect};
use sha2::{Digest as _, Sha256};

use crate::cli::{AgentChoice, InstallHooksArgs, InstallMcpArgs, McpClient};
use crate::config::Config;

use super::{install_hooks, install_mcp};

/// The install-hooks `AgentChoice` for a launchable harness, or `None` for a
/// harness with no install support (Crush has no `AgentChoice`), which is
/// skipped cleanly.
pub(crate) fn agent_choice_for_harness(harness: ManagedHarness) -> Option<AgentChoice> {
    Some(match harness {
        ManagedHarness::Claude => AgentChoice::ClaudeCode,
        ManagedHarness::Codex => AgentChoice::Codex,
        ManagedHarness::OpenCode => AgentChoice::OpenCode,
        ManagedHarness::OpenCode2 => AgentChoice::OpenCode2,
        ManagedHarness::Pi => AgentChoice::Pi,
        ManagedHarness::Omp => AgentChoice::Omp,
        ManagedHarness::Kimi => AgentChoice::KimiCode,
        ManagedHarness::CommandCode => AgentChoice::CommandCode,
        ManagedHarness::Kiro => AgentChoice::KiroCli,
        ManagedHarness::KiroV3 => AgentChoice::KiroCliV3,
        ManagedHarness::Grok => AgentChoice::Grok,
        ManagedHarness::Antigravity => AgentChoice::AntigravityCli,
        ManagedHarness::Copilot => AgentChoice::CopilotCli,
        ManagedHarness::Gemini => AgentChoice::GeminiCli,
        ManagedHarness::Qwen => AgentChoice::QwenCode,
        ManagedHarness::Junie => AgentChoice::Junie,
        // No AgentChoice / installer support.
        ManagedHarness::Crush => return None,
    })
}

/// Where auto-wire records its sentinels. `uninstall` clears it whenever it
/// removes hooks or MCP, so the next managed launch wires again.
pub(crate) fn autowire_state_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("autowire-state")
}

/// Sentinel marking that auto-wire already ran for this agent, binary version
/// and install location. The version re-wires the fresh hook bundle after an
/// upgrade; the hashed hook and MCP config locations give each config home its
/// own first launch.
fn sentinel_path(data_dir: &Path, agent: AgentChoice, targets: &[String]) -> PathBuf {
    let digest = lower_hex(Sha256::digest(targets.join("\n").as_bytes()));
    let name = format!(
        "{}-{}-{}",
        agent.kind().as_str(),
        env!("CARGO_PKG_VERSION"),
        &digest[..16]
    );
    autowire_state_dir(data_dir).join(name)
}

fn write_sentinel(path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // Best-effort: a missing sentinel only costs a redundant idempotent re-apply
    // on the next launch, never wrong behavior.
    let _ = std::fs::write(path, b"");
}

/// Test-only path injections so the wiring can be exercised without resolving —
/// and writing to — the developer's real `$HOME` harness config. In production
/// every field is `None`, so the installers resolve their real per-agent paths.
#[derive(Default)]
pub(crate) struct WireOverrides {
    /// Source directory of the hook script bundle to stage from.
    pub hooks_dir: Option<PathBuf>,
    /// Destination agent hook-config file (else the agent's real path).
    pub hooks_config_file: Option<PathBuf>,
    /// Destination agent MCP-config file (else the agent's real path).
    pub mcp_config_file: Option<PathBuf>,
    /// Refuse every install whose target is not an explicit path under this
    /// directory, instead of letting it reach the real `$HOME` (an installer
    /// default, or a relocation that resolved back to the home). Lets a test
    /// drive `run` without injected targets and still never write outside
    /// its temp dirs.
    pub confine_to: Option<PathBuf>,
}

/// `path` with every existing part resolved through symlinks, so
/// `<root>/link/settings.json` with `link` pointing elsewhere is not under
/// `<root>`; the missing tail is folded lexically. `None` for a relative path
/// or a dangling link, which cannot be placed.
fn resolve_through_links(path: &Path) -> Option<PathBuf> {
    for existing in path.ancestors() {
        match std::fs::canonicalize(existing) {
            Ok(resolved) => {
                let rest = path.strip_prefix(existing).ok()?;
                let joined = ai_memory_workstream::clean_path(&resolved.join(rest));
                // Folding `missing/../link` lands on a part that exists, and
                // creating `missing` lets the write follow `link`: resolve
                // again from there.
                return if rest.components().any(|part| part == Component::ParentDir) {
                    resolve_through_links(&joined)
                } else {
                    Some(joined)
                };
            }
            // A link whose target is missing would be written through.
            Err(_) if std::fs::symlink_metadata(existing).is_ok() => return None,
            Err(_) => {}
        }
    }
    None
}

/// Reads the relocation variables for auto-wire: `run --env` / `--env-file`
/// entries first, then ai-memory's own environment. That is the order the
/// launch plan resolves the native session store in, so hooks, MCP and
/// transcript import agree on one config home. It also records whether any
/// value it handed out came from `--env`.
struct LaunchEnv<'a> {
    effective: &'a super::run::EffectiveChildEnv,
    run_env: &'a [(String, String)],
    from_run_env: Cell<bool>,
}

impl<'a> LaunchEnv<'a> {
    fn new(effective: &'a super::run::EffectiveChildEnv, run_env: &'a [(String, String)]) -> Self {
        Self {
            effective,
            run_env,
            from_run_env: Cell::new(false),
        }
    }

    fn var_os(&self, name: &str) -> Option<OsString> {
        if self.run_env.iter().any(|(key, _)| {
            super::run::environment_keys_equal(OsStr::new(key), OsStr::new(name), cfg!(windows))
        }) {
            self.from_run_env.set(true);
        }
        self.effective.get(name).map(OsStr::to_os_string)
    }
}

/// Where this launch's auto-wire installs, resolved without touching the disk.
struct WireTargets {
    agent: AgentChoice,
    opencode_dialect: Option<OpenCodeDialect>,
    sentinel: PathBuf,
    hook_target: anyhow::Result<PathBuf>,
    /// Whether any relocation variable behind the hook target came from `--env`.
    hook_relocated: bool,
    mcp_client: Option<McpClient>,
    mcp_target: Option<anyhow::Result<PathBuf>>,
    mcp_relocated: bool,
    /// The extensions directory Pi and OMP share under the launch env, when
    /// the installer's own check (which reads ai-memory's environment) would
    /// miss it.
    shared_extensions_dir: Option<PathBuf>,
    /// A `--scope project` Claude Code install covering the launch directory;
    /// hooks are not wired user-level on top of it.
    project_hooks: Option<PathBuf>,
}

#[cfg(test)]
fn wire_targets(
    config: &Config,
    harness: ManagedHarness,
    overrides: &WireOverrides,
    run_env: &[(String, String)],
    launch_cwd: &Path,
) -> Option<WireTargets> {
    let effective_env = super::run::EffectiveChildEnv::with_overrides(&config.runtime_env, run_env);
    wire_targets_with_env(
        config,
        harness,
        overrides,
        run_env,
        &effective_env,
        launch_cwd,
    )
}

/// Whether `harness` still needs this version's auto-wiring here, judged from
/// ai-memory's own environment (a launch's `--env` overrides are not known
/// yet). A jailed launch never wires, so the host uses this to say so.
pub(crate) fn wiring_pending_on_host(
    config: &Config,
    harness: ManagedHarness,
    launch_cwd: &Path,
) -> bool {
    let env = super::run::EffectiveChildEnv::from_runtime(&config.runtime_env);
    let Some(targets) = wire_targets_with_env(
        config,
        harness,
        &WireOverrides::default(),
        &[],
        &env,
        launch_cwd,
    ) else {
        return false;
    };
    if targets.sentinel.exists() {
        return false;
    }
    // The ai-memory plugin carries the hooks and never writes a sentinel.
    !plugin_harness(targets.agent).is_some_and(|plugin| plugin_enabled(config, plugin, &env))
}

fn wire_targets_with_env(
    config: &Config,
    harness: ManagedHarness,
    overrides: &WireOverrides,
    run_env: &[(String, String)],
    effective_env: &super::run::EffectiveChildEnv,
    launch_cwd: &Path,
) -> Option<WireTargets> {
    let agent = agent_choice_for_harness(harness)?;
    let opencode_dialect = match harness {
        ManagedHarness::OpenCode => Some(OpenCodeDialect::V1),
        ManagedHarness::OpenCode2 => Some(OpenCodeDialect::V2),
        _ => None,
    };
    let project_hooks = project_scoped_claude_hooks(agent, launch_cwd);
    let hook_env = LaunchEnv::new(effective_env, run_env);
    let hook_target = install_hooks::hook_config_target_with(agent, &|name| hook_env.var_os(name));
    let mcp_client = install_hooks::mcp_client_for_agent(agent);
    let mcp_env = LaunchEnv::new(effective_env, run_env);
    let mcp_target = mcp_client
        .map(|client| install_mcp::mcp_config_path_with(client, &|name| mcp_env.var_os(name)));
    let sentinel = sentinel_path(
        &config.data_dir,
        agent,
        &[
            opencode_dialect.map_or_else(
                || "dialect:default".to_string(),
                |dialect| format!("opencode-major:{}", dialect.major()),
            ),
            target_key(overrides.hooks_config_file.as_deref(), Some(&hook_target)),
            target_key(overrides.mcp_config_file.as_deref(), mcp_target.as_ref()),
            project_hooks
                .as_deref()
                .map_or_else(|| "none".to_string(), |path| path.display().to_string()),
        ],
    );
    let shared_extensions_dir = match (&overrides.hooks_config_file, &hook_target) {
        (None, Ok(target)) => {
            let launch = LaunchEnv::new(effective_env, run_env);
            let process_env = super::run::EffectiveChildEnv::from_runtime(&config.runtime_env);
            let process = LaunchEnv::new(&process_env, &[]);
            install_hooks::shared_extensions_dir(agent, target, &|name| launch.var_os(name)).filter(
                |_| {
                    install_hooks::shared_extensions_dir(agent, target, &|name| {
                        process.var_os(name)
                    })
                    .is_none()
                },
            )
        }
        _ => None,
    };
    Some(WireTargets {
        agent,
        opencode_dialect,
        sentinel,
        hook_target,
        hook_relocated: hook_env.from_run_env.get(),
        mcp_client,
        mcp_target,
        mcp_relocated: mcp_env.from_run_env.get(),
        shared_extensions_dir,
        project_hooks,
    })
}

/// One sentinel component: the injected path, else the resolved one. A
/// relative `--env` value is made absolute against the directory the installer
/// writes from, so the same relative name in two checkouts keys two sentinels.
fn target_key(injected: Option<&Path>, resolved: Option<&anyhow::Result<PathBuf>>) -> String {
    let key = |path: &Path| {
        std::path::absolute(path)
            .unwrap_or_else(|_| path.to_path_buf())
            .display()
            .to_string()
    };
    match (injected, resolved) {
        (Some(path), _) => key(path),
        (None, Some(Ok(path))) => key(path),
        (None, Some(Err(_))) => "unresolved".to_string(),
        (None, None) => "none".to_string(),
    }
}

/// The installer calls one auto-wire makes. A test override always wins;
/// otherwise a target is pinned only when `--env` moved it, so a launch without
/// `--env` installs exactly where the installers pick on their own.
struct WireInstalls {
    opencode_dialect: Option<OpenCodeDialect>,
    /// One hook install, or one per agent config for a Kiro CLI v2 home that
    /// `--env` relocated.
    hooks: Vec<InstallHooksArgs>,
    /// Why no hook install could be planned, reported like an install failure.
    hooks_skipped: Option<String>,
    mcp: Option<InstallMcpArgs>,
    /// Why the MCP install was not planned, reported like an install failure.
    mcp_skipped: Option<String>,
    shared_extensions_dir: Option<PathBuf>,
}

fn wire_installs(config: &Config, targets: WireTargets, overrides: &WireOverrides) -> WireInstalls {
    let WireTargets {
        agent,
        opencode_dialect,
        hook_target,
        hook_relocated,
        mcp_client,
        mcp_target,
        mcp_relocated,
        shared_extensions_dir,
        ..
    } = targets;
    let infer_opencode_transition = opencode_dialect.is_some() && !config.server_url_configured();
    let server_url = (!infer_opencode_transition).then(|| config.server_url.clone());
    // Only an inline token is handed to the installers as an explicit value.
    // One read from `[auth].bearer_token_file` stays out of rendered configs:
    // hook install persists it to the hook credential files, and MCP install
    // routes it through the bridge or an env-var reference (#552).
    let auth_token = config.auth.renderable_bearer_token().map(str::to_owned);
    let hook_install = |config_file: Option<PathBuf>| InstallHooksArgs {
        absolute_paths: false,
        agent,
        hooks_dir: overrides.hooks_dir.clone(),
        server_url: server_url.clone(),
        auth_token: auth_token.clone(),
        as_user: None,
        apply: true,
        config_file,
        scope: crate::cli::HookInstallScope::Global,
        project_strategy: None,
        capture_assistant: false,
        capture_mode: None,
        no_capture_prompts: false,
        capture_prompts: false,
        profile: None,
    };
    let (hooks, hooks_skipped) = match (&overrides.hooks_config_file, hook_target) {
        (Some(file), _) => (vec![hook_install(Some(file.clone()))], None),
        // Kiro CLI v2 keeps hooks inside each agent config. The installer lists
        // them only under its own KIRO_HOME, and its --config-file names a single
        // config, so a relocated agents directory is expanded here.
        (None, Ok(agents_dir)) if hook_relocated && agent == AgentChoice::KiroCli => {
            match install_hooks::list_kiro_cli_agent_configs(&agents_dir) {
                Ok(files) if !files.is_empty() => (
                    files
                        .into_iter()
                        .map(|file| hook_install(Some(file)))
                        .collect(),
                    None,
                ),
                Ok(_) => (
                    Vec::new(),
                    Some(format!(
                        "no Kiro CLI agent configs found in {}",
                        agents_dir.display()
                    )),
                ),
                Err(error) => (Vec::new(), Some(format!("{error:#}"))),
            }
        }
        (None, Ok(target)) if hook_relocated => (vec![hook_install(Some(target))], None),
        // `--env` set a value the resolver refused (an OMP profile OMP itself
        // rejects). The installer would fall back to ai-memory's own
        // environment and wire a home this launch does not use.
        (None, Err(error)) if hook_relocated => (Vec::new(), Some(format!("{error:#}"))),
        (None, _) => (vec![hook_install(None)], None),
    };
    let outside_confinement = |file: Option<&PathBuf>| {
        overrides.confine_to.as_deref().is_some_and(|root| {
            let root = std::fs::canonicalize(root)
                .unwrap_or_else(|_| ai_memory_workstream::clean_path(root));
            !file
                .and_then(|file| resolve_through_links(file))
                .is_some_and(|file| file.starts_with(root))
        })
    };
    let confinement_refusal = || {
        overrides
            .confine_to
            .as_deref()
            .map_or_else(String::new, |root| {
                format!("refused a target outside {}", root.display())
            })
    };
    let (hooks, hooks_skipped) = if hooks
        .iter()
        .any(|args| outside_confinement(args.config_file.as_ref()))
    {
        (Vec::new(), Some(confinement_refusal()))
    } else {
        (hooks, hooks_skipped)
    };
    let (mcp_file, mcp_error) = match (&overrides.mcp_config_file, mcp_target) {
        (Some(file), _) => (Some(file.clone()), None),
        (None, Some(Ok(target))) if mcp_relocated => (Some(target), None),
        (None, Some(Err(error))) if mcp_relocated => (None, Some(format!("{error:#}"))),
        _ => (None, None),
    };
    let mcp_skipped = mcp_client.and(
        mcp_error.or_else(|| outside_confinement(mcp_file.as_ref()).then(confinement_refusal)),
    );
    let mcp = mcp_client
        .filter(|_| mcp_skipped.is_none())
        .map(|client| InstallMcpArgs {
            client,
            server_url: server_url.clone(),
            name: "ai-memory".to_string(),
            auth_token: auth_token.clone(),
            apply: true,
            config_file: mcp_file,
            session_aware: false,
            flavor: None,
            tool_profile: None,
            token_env_var: false,
            stdio_bridge: false,
            bridge_data_dir: None,
        });
    WireInstalls {
        opencode_dialect,
        hooks,
        hooks_skipped,
        mcp,
        mcp_skipped,
        shared_extensions_dir,
    }
}

/// Ensure the launched harness has ai-memory hooks + MCP installed where this
/// launch's harness will look for them. Best-effort and one-time per install
/// location; never blocks or fails the launch.
///
/// `run_env` is the resolved `--env` / `--env-file` list, so a relocated config
/// home (`--env CLAUDE_CONFIG_DIR=...`) is wired where the harness will read it.
/// Production launches pass [`WireOverrides::default()`] (via
/// [`run_from`](super::run::run_from)); the overrides exist only so the seam can
/// be exercised without writing to the developer's real `$HOME`.
///
/// `launch_cwd` is the directory the harness is launched in — a `resume` may
/// launch into a checkout other than the shell's — and is where a
/// `--scope project` Claude Code install is looked for.
///
/// `skip_mcp` serves degraded offline launches: the hook install is local and
/// idempotent, so it still runs (capture must spool offline), but registering
/// an MCP entry pointing at a server that just proved unreachable would bake a
/// dead endpoint into the harness config. The MCP install is skipped and the
/// sentinel is NOT written, so the next online launch completes the wiring
/// instead of the sentinel suppressing it forever.
#[cfg(test)]
pub(crate) fn ensure_wired_with(
    config: &Config,
    harness: ManagedHarness,
    overrides: &WireOverrides,
    run_env: &[(String, String)],
    launch_cwd: &Path,
) {
    let effective_env = super::run::EffectiveChildEnv::with_overrides(&config.runtime_env, run_env);
    ensure_wired_with_env(
        config,
        harness,
        overrides,
        run_env,
        &effective_env,
        launch_cwd,
        false,
    );
}

/// Whether auto-wiring keeps the client's existing ai-memory bridge instead of
/// rewriting it, and if so the notices to print. Every kept bridge gets the
/// same repair hints, so a moved binary or a changed server is named whichever
/// rule kept the entry (#3125, #3142).
fn kept_bridge_notices(
    config: &Config,
    wiring_config: &Config,
    harness: ManagedHarness,
    args: &InstallMcpArgs,
) -> Option<Vec<String>> {
    let (kept, bridge) = if install_mcp::existing_entry_is_session_aware(
        args.client,
        args.config_file.as_deref(),
        &args.name,
    ) {
        // The sentinel is version-keyed, so this whole step re-runs on every
        // upgrade. install-mcp replaces the `ai-memory` entry wholesale, so a
        // plain re-run would overwrite a session-aware Claude Code bridge the
        // user installed with `install-mcp --session-aware` back to static HTTP,
        // silently disabling per_session for their MCP calls. Preserve it, in
        // the file this launch would write.
        (
            crate::localization::diagnostic(
                &config.i18n,
                format!(
                    "ai-memory: keeping the existing session-aware {} MCP bridge; not \
                 overwriting it with the static HTTP registration.",
                    harness.as_str()
                ),
            ),
            install_mcp::existing_bridge(args),
        )
    } else if wiring_config.auth.token_file_path().is_none()
        && wiring_config.auth.renderable_bearer_token().is_some()
        && !matches!(
            args.client,
            McpClient::Muse | McpClient::Qoder | McpClient::Freebuff | McpClient::Hermes
        )
        && let Some(bridge) = install_mcp::existing_bridge(args)
    {
        (
            crate::localization::diagnostic(
                &config.i18n,
                format!(
                    "ai-memory: keeping the existing {} MCP bridge; not overwriting it \
                 with a static HTTP registration.",
                    harness.as_str()
                ),
            ),
            Some(bridge),
        )
    } else {
        return None;
    };
    let mut notices = vec![kept];
    if let Some(bridge) = bridge {
        if let Some(path) = bridge.missing_executable() {
            notices.push(crate::localization::diagnostic(
                &config.i18n,
                format!(
                    "ai-memory: the bridge executable {} is missing. Update the command in {} to point to the installed ai-memory binary.",
                    path.display(),
                    bridge.file.display()
                ),
            ));
        }
        if let Some(configured) = bridge.different_server(wiring_config, args) {
            notices.push(crate::localization::diagnostic(
                &config.i18n,
                format!(
                    "ai-memory: that bridge targets {}, not the configured {}; change \
                 its --server-url in {} to follow the server.",
                    bridge.target,
                    configured,
                    bridge.file.display()
                ),
            ));
        }
    }
    Some(notices)
}

pub(crate) fn ensure_wired_with_env(
    config: &Config,
    harness: ManagedHarness,
    overrides: &WireOverrides,
    run_env: &[(String, String)],
    effective_env: &super::run::EffectiveChildEnv,
    launch_cwd: &Path,
    skip_mcp: bool,
) {
    let Some(targets) = wire_targets_with_env(
        config,
        harness,
        overrides,
        run_env,
        effective_env,
        launch_cwd,
    ) else {
        return;
    };
    if targets.sentinel.exists() {
        return;
    }
    if let Some(harness) = plugin_harness(targets.agent)
        && plugin_enabled(config, harness, effective_env)
    {
        // No sentinel: the check is two small file reads, and a later
        // `claude plugin uninstall` must let the next launch wire again.
        eprintln!(
            "{}",
            crate::localization::diagnostic(
                &config.i18n,
                format!(
                    "ai-memory: the ai-memory plugin is enabled in {}; it carries the hooks and MCP \
             entry, so this launch wires nothing for it.",
                    harness.agent()
                )
            )
        );
        return;
    }
    let agent = targets.agent;
    let sentinel = targets.sentinel.clone();
    let project_hooks = targets.project_hooks.clone();

    if skip_mcp {
        eprintln!(
            "{}",
            crate::localization::diagnostic(
                &config.i18n,
                format!(
                    "ai-memory: first managed launch of {} here while the server is unreachable — \
             wiring its ai-memory hooks (capture spools locally); the MCP registration waits \
             for the next online launch (disable with --no-autowire or \
             AI_MEMORY_RUN_AUTOWIRE=false).",
                    harness.as_str()
                )
            )
        );
    } else {
        eprintln!(
            "{}",
            crate::localization::diagnostic(
                &config.i18n,
                format!(
                    "ai-memory: first managed launch of {} here — wiring its ai-memory hooks + MCP so \
             capture and recall work (disable with --no-autowire or AI_MEMORY_RUN_AUTOWIRE=false).",
                    harness.as_str()
                )
            )
        );
    }

    let wiring_config = config.for_persistent_wiring();
    let mut installs = wire_installs(&wiring_config, targets, overrides);
    if let Some(project_file) = project_hooks {
        eprintln!(
            "{}",
            crate::localization::diagnostic(
                &config.i18n,
                format!(
                    "ai-memory: project-scoped ai-memory hooks found at {}; not wiring the user-level \
             Claude Code settings on top of them.",
                    project_file.display()
                )
            )
        );
        installs.hooks.clear();
    }
    let warn_hooks = |reason: &str| {
        eprintln!(
            "{}",
            crate::localization::diagnostic(
                &config.i18n,
                format!(
                    "ai-memory: could not auto-install {} hooks ({reason}); continuing launch. \
             Wire them manually with `ai-memory install-hooks --agent {} --apply`.",
                    harness.as_str(),
                    agent.kind().as_str()
                )
            )
        );
    };
    // Install MCP first so a major-version migration has one canonical selected
    // entry before the hook installer infers its endpoint and credential.
    // Not every hook-capable harness has an MCP client the installer can write
    // (e.g. Pi bridges MCP through its generated extension); skip those quietly.
    let mcp_config_path = installs
        .mcp
        .as_ref()
        .and_then(|args| args.config_file.clone());
    let mcp_failure = if skip_mcp {
        // Degraded offline launch: a registration pointing at the unreachable
        // server would cost the harness its recall until the config was
        // edited by hand. Existing registrations are untouched and degrade to
        // no-recall for this run instead; nothing is planned, so nothing can
        // fail or escape a confinement guard.
        installs.mcp = None;
        None
    } else {
        match installs.mcp.take() {
            Some(args) => match kept_bridge_notices(config, &wiring_config, harness, &args) {
                Some(notices) => {
                    for notice in notices {
                        eprintln!("{notice}");
                    }
                    None
                }
                None => install_mcp::run_with_opencode_dialect(
                    &wiring_config,
                    args,
                    installs.opencode_dialect,
                )
                .err()
                .map(|error| format!("{error:#}")),
            },
            None => installs.mcp_skipped,
        }
    };
    if let Some(reason) = &mcp_failure {
        eprintln!(
            "{}",
            crate::localization::diagnostic(
                &config.i18n,
                format!(
                    "ai-memory: could not auto-install the {} MCP server ({reason}); continuing \
             launch. Wire it manually with `ai-memory install-mcp --client {} --apply`.",
                    harness.as_str(),
                    agent.kind().as_str()
                )
            )
        );
    }

    if installs.opencode_dialect.is_some() && mcp_failure.is_some() {
        warn_hooks("the OpenCode MCP transition failed before hook endpoint/token inference");
    } else {
        for args in installs.hooks {
            match install_hooks::run_with_opencode_dialect_and_mcp_path(
                &wiring_config,
                args,
                installs.opencode_dialect,
                mcp_config_path.as_deref(),
            ) {
                Ok(()) => {
                    if let Some(dir) = &installs.shared_extensions_dir {
                        install_hooks::warn_agents_share_extensions_dir(&config.i18n, dir);
                    }
                }
                Err(error) => warn_hooks(&format!("{error:#}")),
            }
        }
        if let Some(reason) = &installs.hooks_skipped {
            warn_hooks(reason);
        }
    }

    // Record the attempt even on partial failure: re-applying an idempotent
    // install on every launch would nag and churn config. A user who wants a
    // retry can re-run install-hooks manually or delete this sentinel under
    // `<data_dir>/autowire-state/`; `ai-memory uninstall` clears them all when
    // it removes hooks or MCP. A degraded offline launch (skip_mcp) is the one
    // exception: its wiring is deliberately half-done, so the sentinel stays
    // unwritten and the next online launch completes the MCP half.
    if !skip_mcp {
        write_sentinel(&sentinel);
    }
}

/// The marketplace plugin that covers `agent`'s wiring, when one exists.
fn plugin_harness(agent: AgentChoice) -> Option<super::agent_plugins::PluginHarness> {
    match agent {
        AgentChoice::ClaudeCode => Some(super::agent_plugins::PluginHarness::ClaudeCode),
        AgentChoice::Codex => Some(super::agent_plugins::PluginHarness::Codex),
        _ => None,
    }
}

/// Whether the ai-memory plugin is enabled for `harness` under `env`.
fn plugin_enabled(
    config: &Config,
    harness: super::agent_plugins::PluginHarness,
    env: &super::run::EffectiveChildEnv,
) -> bool {
    super::run::native_home(config).is_some_and(|home| {
        super::agent_plugins::enabled(harness, &home, &|name| {
            env.get(name).map(OsStr::to_os_string)
        })
        .is_some()
    })
}

/// The `--scope project` Claude Code install covering `launch_cwd`, if any.
/// The operator chose per-checkout capture there, so auto-wire must not add
/// the same hooks to the user-level file on top of it. The path also keys the
/// sentinel, so suppressing hooks for this checkout never gates another one.
fn project_scoped_claude_hooks(agent: AgentChoice, launch_cwd: &Path) -> Option<PathBuf> {
    if agent != AgentChoice::ClaudeCode {
        return None;
    }
    let path = install_hooks::project_claude_settings_local(launch_cwd);
    install_hooks::settings_file_carries_ai_memory_hooks(&path).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_launchable_harness_maps_or_is_deliberately_skipped() {
        // Crush is the one launchable harness with no installer support.
        assert!(agent_choice_for_harness(ManagedHarness::Crush).is_none());
        for harness in [
            ManagedHarness::Claude,
            ManagedHarness::Codex,
            ManagedHarness::OpenCode,
            ManagedHarness::OpenCode2,
            ManagedHarness::Pi,
            ManagedHarness::Omp,
            ManagedHarness::Kimi,
            ManagedHarness::CommandCode,
            ManagedHarness::Kiro,
            ManagedHarness::KiroV3,
            ManagedHarness::Grok,
            ManagedHarness::Antigravity,
            ManagedHarness::Copilot,
            ManagedHarness::Gemini,
            ManagedHarness::Qwen,
            ManagedHarness::Junie,
        ] {
            assert!(
                agent_choice_for_harness(harness).is_some(),
                "{harness:?} must map to an AgentChoice for autowire"
            );
        }
    }

    /// A `--scope project` Claude install in the launch checkout must stop the
    /// auto-wire from adding the same hooks to the user-level file.
    #[test]
    fn project_scoped_claude_hooks_suppress_the_user_level_wire() {
        let project = ai_memory_test_support::tempdir_outside_any_checkout();
        let local = install_hooks::project_claude_settings_local(project.path());
        assert_eq!(
            project_scoped_claude_hooks(AgentChoice::ClaudeCode, project.path()),
            None,
            "no file, nothing to honor"
        );
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(
            &local,
            r#"{"hooks":{"Notification":[{"matcher":"","hooks":[{"type":"command","command":"/usr/bin/n.sh"}]}]}}"#,
        )
        .unwrap();
        assert_eq!(
            project_scoped_claude_hooks(AgentChoice::ClaudeCode, project.path()),
            None,
            "a third-party hook is not an ai-memory install"
        );
        std::fs::write(
            &local,
            r#"{"hooks":{"Stop":[{"matcher":"","hooks":[{"type":"command","command":"AI_MEMORY_HOOK_URL=http://127.0.0.1:49374 /h/.local/share/ai-memory/hooks/claude-code/stop.sh"}]}]}}"#,
        )
        .unwrap();
        assert_eq!(
            project_scoped_claude_hooks(AgentChoice::ClaudeCode, project.path()),
            Some(local)
        );
        assert_eq!(
            project_scoped_claude_hooks(AgentChoice::Codex, project.path()),
            None,
            "only Claude Code reads that file"
        );
    }

    /// End to end: a launch from a checkout with a `--scope project` install
    /// wires MCP but not hooks, and its sentinel is keyed on that checkout, so
    /// a later launch from another checkout still wires hooks there.
    #[test]
    fn a_project_scoped_checkout_suppresses_hooks_without_gating_other_checkouts() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let data = ai_memory_test_support::tempdir_outside_any_checkout();
        let project = ai_memory_test_support::tempdir_outside_any_checkout();
        let local = install_hooks::project_claude_settings_local(project.path());
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(
            &local,
            r#"{"hooks":{"Stop":[{"matcher":"","hooks":[{"type":"command","command":"AI_MEMORY_HOOK_URL=http://127.0.0.1:49374 /h/.local/share/ai-memory/hooks/claude-code/stop.sh"}]}]}}"#,
        )
        .unwrap();
        let settings = data.path().join("claude-settings.json");
        std::fs::write(&settings, "{}").unwrap();
        let mcp = data.path().join("claude.json");
        std::fs::write(&mcp, "{}").unwrap();
        let config = test_config(home.path(), data.path());
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(settings.clone()),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };

        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            project.path(),
        );
        assert_eq!(
            std::fs::read_to_string(&settings).unwrap(),
            "{}",
            "hooks must not be wired user-level over a project-scoped install"
        );
        assert!(
            std::fs::read_to_string(&mcp).unwrap().contains("ai-memory"),
            "MCP is still wired"
        );
        let project_sentinel = wire_targets(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            project.path(),
        )
        .unwrap()
        .sentinel;
        assert!(project_sentinel.exists(), "the attempt is still recorded");

        // Another checkout has no project install: its own sentinel, so hooks wire.
        let elsewhere = ai_memory_test_support::tempdir_outside_any_checkout();
        let other_sentinel = wire_targets(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            elsewhere.path(),
        )
        .unwrap()
        .sentinel;
        assert_ne!(
            project_sentinel, other_sentinel,
            "suppression for one checkout must not gate another"
        );
        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            elsewhere.path(),
        );
        assert!(
            install_hooks::settings_file_carries_ai_memory_hooks(&settings),
            "a checkout without a project install must still get user-level hooks"
        );
    }

    #[test]
    fn kimi_maps_to_the_kimi_agent_and_client() {
        let agent = agent_choice_for_harness(ManagedHarness::Kimi).unwrap();
        assert_eq!(agent.kind().as_str(), "kimi-code");
        assert!(
            install_hooks::mcp_client_for_agent(agent).is_some(),
            "Kimi has an MCP client the installer can write"
        );
    }

    #[test]
    fn pi_wires_hooks_but_has_no_mcp_client() {
        let agent = agent_choice_for_harness(ManagedHarness::Pi).unwrap();
        assert!(
            install_hooks::mcp_client_for_agent(agent).is_none(),
            "Pi bridges MCP through its extension, not a native mcp.json"
        );
    }

    #[test]
    fn opencode_major_transition_changes_the_autowire_sentinel() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        let overrides = WireOverrides::default();
        let v1 = wire_targets(
            &config,
            ManagedHarness::OpenCode,
            &overrides,
            &[],
            &config.data_dir,
        )
        .unwrap();
        let v2 = wire_targets(
            &config,
            ManagedHarness::OpenCode2,
            &overrides,
            &[],
            &config.data_dir,
        )
        .unwrap();
        assert_ne!(v1.sentinel, v2.sentinel);
    }

    #[test]
    fn opencode_autowire_migrates_mcp_before_hooks_infer_transition_settings() {
        let data = tempfile::tempdir().unwrap();
        let plugin = data.path().join("plugins/ai-memory-opencode2.ts");
        let mcp = data.path().join("opencode.json");
        std::fs::write(
            &mcp,
            r#"{"mcp":{"ai-memory":{"type":"remote","url":"http://transition-host:49374/mcp","enabled":true,"headers":{"Authorization":"Bearer transition-token"}}}}"#,
        )
        .unwrap();
        let config = Config {
            data_dir: data.path().join("data"),
            run_autowire: true,
            ..Config::default()
        };
        let overrides = WireOverrides {
            hooks_config_file: Some(plugin.clone()),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };

        ensure_wired_with(
            &config,
            ManagedHarness::OpenCode2,
            &overrides,
            &[],
            &config.data_dir,
        );

        let mcp: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(mcp).unwrap()).unwrap();
        assert!(mcp.pointer("/mcp/ai-memory").is_none());
        assert_eq!(
            mcp.pointer("/mcp/servers/ai-memory/url"),
            Some(&serde_json::json!("http://transition-host:49374/mcp"))
        );
        assert!(
            std::fs::read_to_string(plugin)
                .unwrap()
                .contains("http://transition-host:49374")
        );
        assert_eq!(
            crate::config::read_hook_auth_token(&config.data_dir).as_deref(),
            Some("transition-token")
        );
    }

    #[test]
    fn opencode_autowire_does_not_write_hooks_when_mcp_transition_conflicts() {
        let data = tempfile::tempdir().unwrap();
        let plugin = data.path().join("plugins/ai-memory-opencode2.ts");
        let mcp = data.path().join("opencode.json");
        let initial = r#"{"mcp":{"ai-memory":{"type":"remote","url":"http://v1-host:49374/mcp","enabled":true},"servers":{"ai-memory":{"type":"remote","url":"http://v2-host:49374/mcp","oauth":false}}}}"#;
        std::fs::write(&mcp, initial).unwrap();
        let config = Config {
            data_dir: data.path().join("data"),
            run_autowire: true,
            ..Config::default()
        };
        let overrides = WireOverrides {
            hooks_config_file: Some(plugin.clone()),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };

        ensure_wired_with(
            &config,
            ManagedHarness::OpenCode2,
            &overrides,
            &[],
            &config.data_dir,
        );

        assert!(!plugin.exists());
        assert_eq!(std::fs::read_to_string(mcp).unwrap(), initial);
        assert!(crate::config::read_hook_auth_token(&config.data_dir).is_none());
    }

    #[test]
    fn sentinel_keys_on_agent_version_and_install_targets() {
        let dir = Path::new("/data");
        let targets = |hooks: &str| vec![hooks.to_string(), "/cfg/.claude.json".to_string()];
        let claude = sentinel_path(dir, AgentChoice::ClaudeCode, &targets("/a/settings.json"));
        let codex = sentinel_path(dir, AgentChoice::Codex, &targets("/a/settings.json"));
        assert_ne!(claude, codex, "different agents get distinct sentinels");
        assert_eq!(
            claude,
            sentinel_path(dir, AgentChoice::ClaudeCode, &targets("/a/settings.json")),
            "the same install targets reuse the sentinel"
        );
        assert_ne!(
            claude,
            sentinel_path(dir, AgentChoice::ClaudeCode, &targets("/b/settings.json")),
            "another config home gets its own first launch"
        );
        assert!(claude.starts_with("/data/autowire-state/"));
        let prefix = format!("claude-code-{}-", env!("CARGO_PKG_VERSION"));
        assert!(
            claude
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix)),
            "sentinel names the agent and version first: {claude:?}"
        );
    }

    /// `--env CLAUDE_CONFIG_DIR=.claude-work` names a different home in each
    /// checkout, so the sentinel must key on the absolute path.
    #[test]
    fn a_relative_target_keys_on_its_absolute_path() {
        let relative = PathBuf::from(".claude-work").join("settings.json");
        let key = target_key(None, Some(&Ok(relative.clone())));
        assert!(Path::new(&key).is_absolute(), "{key}");
        assert!(Path::new(&key).ends_with(&relative), "{key}");
    }

    /// The planned installs for a launch, without running them.
    fn planned_installs(
        config: &Config,
        harness: ManagedHarness,
        run_env: &[(String, String)],
    ) -> WireInstalls {
        let overrides = WireOverrides::default();
        let targets = wire_targets(config, harness, &overrides, run_env, &config.data_dir).unwrap();
        wire_installs(config, targets, &overrides)
    }

    fn env_pair(name: &str, value: &Path) -> Vec<(String, String)> {
        vec![(name.to_string(), value.display().to_string())]
    }

    /// `run --env` moves a config home, so auto-wire must install where that
    /// harness will read. Only the plan is built: nothing is written, so a
    /// regression here cannot reach the developer's real config.
    #[test]
    fn run_env_points_hooks_and_mcp_at_the_relocated_config_home() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        let root = data.path().join("relocated");
        for (harness, var, hooks, mcp) in [
            (
                ManagedHarness::Claude,
                "CLAUDE_CONFIG_DIR",
                "settings.json",
                Some(".claude.json"),
            ),
            (
                ManagedHarness::Codex,
                "CODEX_HOME",
                "hooks.json",
                Some("config.toml"),
            ),
            (
                ManagedHarness::Pi,
                "PI_CODING_AGENT_DIR",
                "extensions/ai-memory-pi.ts",
                None,
            ),
            (
                ManagedHarness::Omp,
                "PI_CODING_AGENT_DIR",
                "extensions/ai-memory-omp.ts",
                Some("mcp.json"),
            ),
            (
                ManagedHarness::Kimi,
                "KIMI_CODE_HOME",
                "config.toml",
                Some("mcp.json"),
            ),
            (
                ManagedHarness::KiroV3,
                "KIRO_HOME",
                "hooks/ai-memory.json",
                Some("settings/mcp.json"),
            ),
            (
                ManagedHarness::Grok,
                "GROK_HOME",
                "hooks/ai-memory.json",
                Some("config.toml"),
            ),
            (
                ManagedHarness::Copilot,
                "COPILOT_HOME",
                "hooks/ai-memory.json",
                Some("mcp-config.json"),
            ),
            (
                ManagedHarness::Gemini,
                "GEMINI_CLI_HOME",
                ".gemini/settings.json",
                Some(".gemini/settings.json"),
            ),
            // `QWEN_HOME` is the whole `~/.qwen`; nothing is appended.
            (
                ManagedHarness::Qwen,
                "QWEN_HOME",
                "settings.json",
                Some("settings.json"),
            ),
            (
                ManagedHarness::Junie,
                "JUNIE_HOME",
                "config.json",
                Some("mcp/mcp.json"),
            ),
        ] {
            let installs = planned_installs(&config, harness, &env_pair(var, &root));
            assert_eq!(installs.hooks.len(), 1, "{harness:?}");
            assert_eq!(
                installs.hooks[0].config_file,
                Some(root.join(hooks)),
                "{harness:?} hooks must follow --env {var}"
            );
            assert_eq!(
                installs.mcp.and_then(|args| args.config_file),
                mcp.map(|relative| root.join(relative)),
                "{harness:?} MCP must follow --env {var}"
            );
        }
    }

    /// `--env` wins over ai-memory's own environment, and an empty value still
    /// masks the process one, the same layering native-session resolution uses.
    #[test]
    fn launch_env_prefers_run_env_and_records_it() {
        let process = crate::commands::run::EffectiveChildEnv::for_tests([("PATH", "/process")]);
        let process_only = LaunchEnv::new(&process, &[]);
        assert_eq!(
            process_only.var_os("PATH"),
            Some(OsString::from("/process"))
        );
        assert!(!process_only.from_run_env.get());

        let run_env = [("PATH".to_string(), "/from-run-env".to_string())];
        let effective = crate::commands::run::EffectiveChildEnv::with_overrides_for_platform(
            process.entries(),
            &run_env,
            false,
        );
        let layered = LaunchEnv::new(&effective, &run_env);
        assert_eq!(
            layered.var_os("PATH"),
            Some(OsString::from("/from-run-env"))
        );
        assert!(layered.from_run_env.get());

        let empty = [("PATH".to_string(), String::new())];
        let effective = crate::commands::run::EffectiveChildEnv::with_overrides_for_platform(
            process.entries(),
            &empty,
            false,
        );
        assert_eq!(
            LaunchEnv::new(&effective, &empty).var_os("PATH"),
            Some(OsString::new())
        );
    }

    /// A named OMP profile owns its agent dir and ignores
    /// `PI_CODING_AGENT_DIR`, as OMP does, so both the extension and the MCP
    /// file move there.
    #[test]
    fn run_env_omp_profile_moves_extension_and_mcp() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        let run_env = [
            (
                "PI_CODING_AGENT_DIR".to_string(),
                data.path().join("pi-family").display().to_string(),
            ),
            ("OMP_PROFILE".to_string(), "work".to_string()),
            // Blank masks a PI_CONFIG_DIR the developer's shell may export.
            ("PI_CONFIG_DIR".to_string(), String::new()),
        ];
        let installs = planned_installs(&config, ManagedHarness::Omp, &run_env);
        let agent_dir: PathBuf = [".omp", "profiles", "work", "agent"].iter().collect();
        let extension = installs.hooks[0].config_file.clone().unwrap();
        assert!(
            extension.ends_with(agent_dir.join("extensions").join("ai-memory-omp.ts")),
            "{}",
            extension.display()
        );
        let mcp = installs.mcp.and_then(|args| args.config_file).unwrap();
        assert!(
            mcp.ends_with(agent_dir.join("mcp.json")),
            "{}",
            mcp.display()
        );
    }

    /// `--env PI_CONFIG_DIR` renames OMP's root for this launch, so both the
    /// extension and `mcp.json` follow it.
    #[test]
    fn run_env_pi_config_dir_moves_extension_and_mcp() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        let run_env = [
            ("PI_CONFIG_DIR".to_string(), ".omp-alt".to_string()),
            ("PI_CODING_AGENT_DIR".to_string(), String::new()),
            ("OMP_PROFILE".to_string(), String::new()),
        ];
        let installs = planned_installs(&config, ManagedHarness::Omp, &run_env);
        let agent_dir: PathBuf = [".omp-alt", "agent"].iter().collect();
        let extension = installs.hooks[0].config_file.clone().unwrap();
        assert!(
            extension.ends_with(agent_dir.join("extensions").join("ai-memory-omp.ts")),
            "{}",
            extension.display()
        );
        let mcp = installs.mcp.and_then(|args| args.config_file).unwrap();
        assert!(
            mcp.ends_with(agent_dir.join("mcp.json")),
            "{}",
            mcp.display()
        );
    }

    /// A blank `--env` value masks the process one and counts as unset, so
    /// hooks, MCP and native session import all fall back to the defaults the
    /// installers pick on their own, never to a whitespace-named directory.
    #[test]
    fn blank_run_env_relocation_falls_back_to_defaults_everywhere() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        for (harness, vars) in [
            (ManagedHarness::Claude, &["CLAUDE_CONFIG_DIR"][..]),
            (ManagedHarness::Codex, &["CODEX_HOME"][..]),
            (
                ManagedHarness::Pi,
                &["PI_CODING_AGENT_SESSION_DIR", "PI_CODING_AGENT_DIR"][..],
            ),
            (
                ManagedHarness::Omp,
                &[
                    "PI_CODING_AGENT_SESSION_DIR",
                    "PI_CODING_AGENT_DIR",
                    "OMP_PROFILE",
                    "PI_CONFIG_DIR",
                    "XDG_DATA_HOME",
                ][..],
            ),
            (ManagedHarness::Kimi, &["KIMI_CODE_HOME"][..]),
            (ManagedHarness::KiroV3, &["KIRO_HOME"][..]),
            (ManagedHarness::Grok, &["GROK_HOME"][..]),
            (ManagedHarness::Copilot, &["COPILOT_HOME"][..]),
            (ManagedHarness::Gemini, &["GEMINI_CLI_HOME"][..]),
            (ManagedHarness::Qwen, &["QWEN_HOME"][..]),
            (ManagedHarness::Junie, &["JUNIE_HOME"][..]),
        ] {
            let run_env: Vec<_> = vars
                .iter()
                .map(|name| (name.to_string(), "   ".to_string()))
                .collect();
            let agent = agent_choice_for_harness(harness).unwrap();
            let installs = planned_installs(&config, harness, &run_env);
            assert_eq!(
                installs.hooks[0].config_file,
                install_hooks::hook_config_target_with(agent, &|_| None).ok(),
                "{harness:?} hooks"
            );
            if let Some(client) = install_hooks::mcp_client_for_agent(agent) {
                assert_eq!(
                    installs.mcp.and_then(|args| args.config_file),
                    install_mcp::mcp_config_path_with(client, &|_| None).ok(),
                    "{harness:?} MCP"
                );
            }
            let plan = ai_memory_workstream::build_launch_plan_with_env(
                harness,
                None,
                Vec::new(),
                None,
                &run_env,
                Some(ai_memory_workstream::LaunchRoots {
                    home: home.path(),
                    cwd: home.path(),
                }),
            )
            .unwrap();
            assert_eq!(plan.session_dir, None, "{harness:?} session store");
        }
    }

    /// `run pi|omp --env PI_CODING_AGENT_DIR=...` can put both agents in one
    /// extensions directory that ai-memory's own environment never sees, so
    /// auto-wire must report the double capture itself.
    #[test]
    fn run_env_shared_pi_family_dir_is_reported() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        let root = data.path().join("pi-family");
        let overrides = WireOverrides::default();
        for harness in [ManagedHarness::Pi, ManagedHarness::Omp] {
            let shared = |run_env: &[(String, String)]| {
                wire_targets(&config, harness, &overrides, run_env, &config.data_dir)
                    .unwrap()
                    .shared_extensions_dir
            };
            assert_eq!(
                shared(&env_pair("PI_CODING_AGENT_DIR", &root)),
                Some(root.join("extensions")),
                "{harness:?}"
            );
            let profiled = [
                (
                    "PI_CODING_AGENT_DIR".to_string(),
                    root.display().to_string(),
                ),
                ("OMP_PROFILE".to_string(), "work".to_string()),
            ];
            assert_eq!(shared(&profiled), None, "{harness:?} with an OMP profile");
        }
        assert_eq!(
            wire_targets(
                &config,
                ManagedHarness::Claude,
                &overrides,
                &env_pair("PI_CODING_AGENT_DIR", &root),
                &config.data_dir,
            )
            .unwrap()
            .shared_extensions_dir,
            None
        );
    }

    /// The test guard plans only installs whose target is an explicit path
    /// under its root, so a test that drives `run` without injected paths
    /// cannot reach the real home, including through a relocation that
    /// resolves back to it.
    #[test]
    fn confined_installs_refuse_targets_outside_the_root() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        let overrides = WireOverrides {
            confine_to: Some(data.path().to_path_buf()),
            ..WireOverrides::default()
        };
        let plan = |harness: ManagedHarness, run_env: &[(String, String)]| {
            let targets =
                wire_targets(&config, harness, &overrides, run_env, &config.data_dir).unwrap();
            wire_installs(&config, targets, &overrides)
        };
        let blank = [("CLAUDE_CONFIG_DIR".to_string(), "  ".to_string())];
        let profiled = [("OMP_PROFILE".to_string(), "work".to_string())];
        let escaping = env_pair(
            "CLAUDE_CONFIG_DIR",
            &data.path().join("..").join("elsewhere"),
        );
        for (harness, run_env) in [
            (ManagedHarness::Claude, &[][..]),
            (ManagedHarness::Claude, &blank[..]),
            (ManagedHarness::Omp, &profiled[..]),
            (ManagedHarness::Claude, &escaping[..]),
        ] {
            let refused = plan(harness, run_env);
            assert!(refused.hooks.is_empty(), "{harness:?} {run_env:?}");
            assert!(refused.mcp.is_none(), "{harness:?} {run_env:?}");
            assert!(
                refused.hooks_skipped.is_some() && refused.mcp_skipped.is_some(),
                "{harness:?} {run_env:?}"
            );
        }

        let root = data.path().join("claude-home");
        let pinned = plan(
            ManagedHarness::Claude,
            &env_pair("CLAUDE_CONFIG_DIR", &root),
        );
        assert_eq!(pinned.hooks.len(), 1);
        assert_eq!(
            pinned.hooks[0].config_file,
            Some(root.join("settings.json"))
        );
        assert_eq!(
            pinned.mcp.and_then(|args| args.config_file),
            Some(root.join(".claude.json"))
        );
        assert_eq!(pinned.hooks_skipped, None);
        assert_eq!(pinned.mcp_skipped, None);
    }

    /// A symlink under the root leads out of it, and a dangling one would be
    /// written through, so neither counts as inside.
    #[cfg(unix)]
    #[test]
    fn confined_installs_refuse_symlinks_out_of_the_root() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        let overrides = WireOverrides {
            confine_to: Some(data.path().to_path_buf()),
            ..WireOverrides::default()
        };
        let linked = data.path().join("linked");
        std::os::unix::fs::symlink(outside.path(), &linked).unwrap();
        let dangling = data.path().join("dangling");
        std::os::unix::fs::symlink(outside.path().join("missing"), &dangling).unwrap();
        let inside = data.path().join("inside");
        std::fs::create_dir(&inside).unwrap();
        let looped = data.path().join("looped");
        std::os::unix::fs::symlink(&inside, &looped).unwrap();
        let plan = |dir: &Path| {
            let run_env = env_pair("CLAUDE_CONFIG_DIR", dir);
            let targets = wire_targets(
                &config,
                ManagedHarness::Claude,
                &overrides,
                &run_env,
                &config.data_dir,
            )
            .unwrap();
            wire_installs(&config, targets, &overrides)
        };
        let detour = data.path().join("missing").join("..").join("linked");
        for dir in [
            &linked,
            &dangling,
            &linked.join("..").join("elsewhere"),
            &detour,
        ] {
            let refused = plan(dir);
            assert!(refused.hooks.is_empty(), "{dir:?}");
            assert!(refused.mcp.is_none(), "{dir:?}");
        }
        let kept = plan(&looped);
        assert_eq!(kept.hooks.len(), 1);
        assert!(kept.mcp.is_some());
    }

    /// A profile OMP refuses, set through `--env`, is reported instead of
    /// letting the installers resolve again from ai-memory's own environment
    /// and wire a profile this launch does not use.
    #[test]
    fn run_env_invalid_omp_profile_is_reported_not_rerouted() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        let run_env = [("OMP_PROFILE".to_string(), "Work".to_string())];
        let installs = planned_installs(&config, ManagedHarness::Omp, &run_env);
        assert!(installs.hooks.is_empty());
        assert!(installs.mcp.is_none());
        for reason in [&installs.hooks_skipped, &installs.mcp_skipped] {
            assert!(
                reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("Invalid OMP profile")),
                "{reason:?}"
            );
        }
    }

    /// Without `--env` relocating anything, auto-wire leaves target selection to
    /// the installers, exactly as before `--env` reached it.
    #[test]
    fn without_a_relocating_run_env_the_installers_pick_their_own_targets() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        let unrelated = [("SOME_PROVIDER_KEY".to_string(), "x".to_string())];
        for run_env in [&[][..], &unrelated[..]] {
            for harness in [ManagedHarness::Claude, ManagedHarness::Codex] {
                let installs = planned_installs(&config, harness, run_env);
                assert_eq!(installs.hooks.len(), 1);
                assert_eq!(installs.hooks[0].config_file, None, "{harness:?}");
                assert_eq!(
                    installs.mcp.and_then(|args| args.config_file),
                    None,
                    "{harness:?}"
                );
            }
        }
    }

    #[test]
    fn each_config_home_gets_its_own_sentinel() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        let overrides = WireOverrides::default();
        let sentinel = |dir: &str| {
            let run_env = env_pair("CLAUDE_CONFIG_DIR", &data.path().join(dir));
            wire_targets(
                &config,
                ManagedHarness::Claude,
                &overrides,
                &run_env,
                &config.data_dir,
            )
            .unwrap()
            .sentinel
        };
        assert_eq!(sentinel("work"), sentinel("work"));
        assert_ne!(
            sentinel("work"),
            sentinel("personal"),
            "a second account must not reuse the first account's sentinel"
        );
    }

    /// The multi-account sentinel bug: wiring one config home used to mark the
    /// agent as wired for every other one. Both paths are injected, so the real
    /// installers run without leaving the temp dirs; how `--env` picks those
    /// paths is covered by the plan tests above.
    #[test]
    fn a_second_config_home_is_wired_after_the_first() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let data = ai_memory_test_support::tempdir_outside_any_checkout();
        let config = test_config(home.path(), data.path());
        let account = |name: &str| {
            let dir = data.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            WireOverrides {
                hooks_dir: Some(repo_hooks()),
                hooks_config_file: Some(dir.join("settings.json")),
                mcp_config_file: Some(dir.join(".claude.json")),
                ..WireOverrides::default()
            }
        };
        let work = account("work");
        let personal = account("personal");
        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &work,
            &[],
            &config.data_dir,
        );
        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &personal,
            &[],
            &config.data_dir,
        );
        for overrides in [&work, &personal] {
            let settings = overrides.hooks_config_file.as_ref().unwrap();
            let mcp = overrides.mcp_config_file.as_ref().unwrap();
            assert!(
                std::fs::read_to_string(settings)
                    .is_ok_and(|s| s.contains("ai-memory") || s.contains("ai_memory")),
                "hooks missing in {}",
                settings.display()
            );
            assert!(
                std::fs::read_to_string(mcp).is_ok_and(|s| s.contains("ai-memory")),
                "MCP missing in {}",
                mcp.display()
            );
        }
    }

    /// Kiro CLI v2 has no single hook file: a relocated home is expanded into one
    /// install per existing agent config, and an empty one is reported instead
    /// of silently wiring nothing.
    #[test]
    fn kiro_v2_relocated_by_run_env_wires_each_agent_config() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        let kiro_home = data.path().join("kiro");
        let agents = kiro_home.join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        let run_env = env_pair("KIRO_HOME", &kiro_home);

        let empty = planned_installs(&config, ManagedHarness::Kiro, &run_env);
        assert!(empty.hooks.is_empty());
        assert!(
            empty
                .hooks_skipped
                .as_deref()
                .is_some_and(|reason| reason.contains("no Kiro CLI agent configs")),
            "an empty relocated agents dir must be reported: {:?}",
            empty.hooks_skipped
        );

        for name in ["default.json", "review.json"] {
            std::fs::write(agents.join(name), "{}").unwrap();
        }
        std::fs::write(agents.join("notes.txt"), "not an agent").unwrap();
        let installs = planned_installs(&config, ManagedHarness::Kiro, &run_env);
        let mut files: Vec<_> = installs
            .hooks
            .iter()
            .filter_map(|args| args.config_file.clone())
            .collect();
        files.sort();
        assert_eq!(
            files,
            vec![agents.join("default.json"), agents.join("review.json")]
        );
        assert_eq!(installs.hooks_skipped, None);
        assert_eq!(
            installs.mcp.and_then(|args| args.config_file),
            Some(kiro_home.join("settings").join("mcp.json"))
        );
    }

    /// The autowire target table must agree with the default each installer
    /// resolves on its own, or the sentinel would key on a path nothing writes.
    #[test]
    fn every_auto_wired_agent_resolves_its_installer_default() {
        let process_env = |name: &str| std::env::var_os(name);
        for (agent, installer_default) in [
            (
                AgentChoice::ClaudeCode,
                install_hooks::claude_settings_path(),
            ),
            (
                AgentChoice::Codex,
                install_hooks::codex_hooks_path(&crate::config::RuntimeEnv::from_process()),
            ),
            (AgentChoice::OpenCode, install_hooks::opencode_plugin_path()),
            (
                AgentChoice::OpenCode2,
                install_hooks::opencode2_plugin_path(),
            ),
            (AgentChoice::Pi, install_hooks::pi_extension_path()),
            (AgentChoice::Omp, install_hooks::omp_extension_path(None)),
            (
                AgentChoice::KimiCode,
                install_hooks::kimi_code_config_path(),
            ),
            (
                AgentChoice::CommandCode,
                install_hooks::command_code_settings_path(),
            ),
            (AgentChoice::KiroCli, install_hooks::kiro_cli_agents_dir()),
            (
                AgentChoice::KiroCliV3,
                install_hooks::kiro_cli_v3_hooks_path(),
            ),
            (AgentChoice::Grok, install_hooks::grok_hooks_path()),
            (
                AgentChoice::AntigravityCli,
                install_hooks::antigravity_hooks_path(),
            ),
            (
                AgentChoice::CopilotCli,
                install_hooks::copilot_cli_hooks_path(),
            ),
            (
                AgentChoice::GeminiCli,
                install_hooks::gemini_settings_path(),
            ),
            (
                AgentChoice::QwenCode,
                install_hooks::qwen_code_settings_path(),
            ),
            (AgentChoice::Junie, install_hooks::junie_config_path()),
        ] {
            assert_eq!(
                install_hooks::hook_config_target_with(agent, &process_env).ok(),
                installer_default.ok(),
                "{agent:?}"
            );
        }
        for harness in [
            ManagedHarness::Claude,
            ManagedHarness::Codex,
            ManagedHarness::OpenCode,
            ManagedHarness::OpenCode2,
            ManagedHarness::Pi,
            ManagedHarness::Omp,
            ManagedHarness::Kimi,
            ManagedHarness::CommandCode,
            ManagedHarness::Kiro,
            ManagedHarness::KiroV3,
            ManagedHarness::Grok,
            ManagedHarness::Antigravity,
            ManagedHarness::Copilot,
            ManagedHarness::Gemini,
            ManagedHarness::Qwen,
            ManagedHarness::Junie,
        ] {
            let agent = agent_choice_for_harness(harness).unwrap();
            assert!(
                install_hooks::hook_config_target_with(agent, &|_| None).is_ok()
                    || crate::commands::path_util::home_dir().is_none(),
                "{harness:?} is auto-wired but has no hook target"
            );
        }
    }

    const SESSION_AWARE_BRIDGE: &str = r#"{
  "mcpServers": {
    "ai-memory": {
      "type": "stdio",
      "command": "ai-memory",
      "args": ["mcp-bridge", "--server-url", "http://127.0.0.1:49374/mcp"]
    }
  }
}"#;

    fn test_config(home: &Path, data_dir: &Path) -> Config {
        let mut config = Config::load(None, Some(home.to_path_buf())).unwrap();
        config.data_dir = data_dir.to_path_buf();
        config.run_autowire = true;
        config
    }

    fn repo_hooks() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../hooks")
    }

    /// The degraded offline wiring contract: hooks are installed (capture must
    /// spool locally), the MCP registration is left alone (a dead endpoint
    /// would be baked into harness config otherwise), and no sentinel is
    /// written, so the next online launch completes the MCP half.
    #[test]
    fn skip_mcp_wires_hooks_only_and_writes_no_sentinel() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let data = ai_memory_test_support::tempdir_outside_any_checkout();
        let settings = data.path().join("claude-settings.json");
        std::fs::write(&settings, "{}").unwrap();
        let mcp = data.path().join("claude.json");
        std::fs::write(&mcp, r#"{"existingMcpKey":"keep me too"}"#).unwrap();

        let config = test_config(home.path(), data.path());
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(settings.clone()),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        let effective_env =
            super::super::run::EffectiveChildEnv::with_overrides(&config.runtime_env, &[]);
        ensure_wired_with_env(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            &effective_env,
            &config.data_dir,
            true,
        );

        let hooks_json = std::fs::read_to_string(&settings).unwrap();
        assert!(
            hooks_json.contains("ai-memory") || hooks_json.contains("ai_memory"),
            "the ai-memory hook must be installed offline: {hooks_json}"
        );
        let mcp_json = std::fs::read_to_string(&mcp).unwrap();
        assert!(
            !mcp_json.contains("ai-memory"),
            "no MCP registration may be written for an unreachable server: {mcp_json}"
        );
        assert!(
            mcp_json.contains("existingMcpKey"),
            "the MCP file must be untouched: {mcp_json}"
        );
        let sentinel = wire_targets(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            &config.data_dir,
        )
        .unwrap()
        .sentinel;
        assert!(
            !sentinel.exists(),
            "an offline half-wiring must not gate the next online launch"
        );

        // The next online launch completes the wiring and records the attempt.
        ensure_wired_with_env(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            &effective_env,
            &config.data_dir,
            false,
        );
        assert!(
            std::fs::read_to_string(&mcp).unwrap().contains("ai-memory"),
            "the online completion installs the MCP entry"
        );
        assert!(sentinel.exists(), "the completed wiring is recorded");
    }

    /// An enabled ai-memory Claude Code plugin already carries the hooks and
    /// MCP entry, so a managed launch writes neither (adversarial: the files
    /// stay absent). Control: with the plugin disabled the same launch wires
    /// both, so the plugin state is what decided it.
    #[test]
    fn an_enabled_plugin_leaves_the_harness_unwired() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let data = ai_memory_test_support::tempdir_outside_any_checkout();
        crate::commands::agent_plugins::test_support::install_claude_plugin(
            home.path(),
            "3.0.0",
            true,
        );
        let claude = home.path().join(".claude");
        let settings = claude.join("settings.json");
        let mcp = claude.join(".claude.json");

        let mut config = test_config(home.path(), data.path());
        config.home_dir = Some(home.path().to_string_lossy().into_owned());
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(settings.clone()),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        let run_env = env_pair("CLAUDE_CONFIG_DIR", &claude);
        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &run_env,
            &config.data_dir,
        );
        assert!(
            !std::fs::read_to_string(&settings)
                .unwrap()
                .contains("\"hooks\""),
            "no settings hooks beside the plugin"
        );
        assert!(!mcp.exists(), "no MCP entry beside the plugin");

        crate::commands::agent_plugins::test_support::install_claude_plugin(
            home.path(),
            "3.0.0",
            false,
        );
        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &run_env,
            &config.data_dir,
        );
        assert!(
            install_hooks::settings_file_carries_ai_memory_hooks(&settings),
            "a disabled plugin is wired around as before"
        );
        assert!(mcp.exists());
    }

    /// The load-bearing "won't mess up any harness" guarantee: auto-wire installs
    /// the harness's hooks + MCP while preserving unrelated user config, and a
    /// second launch is a clean no-op (no duplication, no churn). Paths are
    /// injected so the test never touches the developer's real `$HOME`.
    #[test]
    fn wiring_installs_and_preserves_user_config_then_is_idempotent() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let data = ai_memory_test_support::tempdir_outside_any_checkout();
        let settings = data.path().join("claude-settings.json");
        std::fs::write(&settings, r#"{"existingUserKey":"keep me"}"#).unwrap();
        let mcp = data.path().join("claude.json");
        std::fs::write(&mcp, r#"{"existingMcpKey":"keep me too"}"#).unwrap();

        let config = test_config(home.path(), data.path());
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(settings.clone()),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            &config.data_dir,
        );

        let hooks_json = std::fs::read_to_string(&settings).unwrap();
        assert!(
            hooks_json.contains("existingUserKey"),
            "unrelated user settings must be preserved: {hooks_json}"
        );
        assert!(
            hooks_json.contains("ai-memory") || hooks_json.contains("ai_memory"),
            "the ai-memory hook must be installed: {hooks_json}"
        );
        let mcp_json = std::fs::read_to_string(&mcp).unwrap();
        assert!(
            mcp_json.contains("existingMcpKey"),
            "unrelated MCP config must be preserved: {mcp_json}"
        );
        assert!(
            mcp_json.contains("ai-memory"),
            "the ai-memory MCP server must be installed: {mcp_json}"
        );
        assert!(
            wire_targets(
                &config,
                ManagedHarness::Claude,
                &overrides,
                &[],
                &config.data_dir
            )
            .unwrap()
            .sentinel
            .exists(),
            "the attempt must be recorded"
        );

        // Second launch: the sentinel gates it, so the files are byte-identical.
        let before_hooks = std::fs::read(&settings).unwrap();
        let before_mcp = std::fs::read(&mcp).unwrap();
        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            &config.data_dir,
        );
        assert_eq!(
            std::fs::read(&settings).unwrap(),
            before_hooks,
            "a gated re-launch must not rewrite hook config"
        );
        assert_eq!(
            std::fs::read(&mcp).unwrap(),
            before_mcp,
            "a gated re-launch must not rewrite MCP config"
        );
    }

    /// Auto-wire must not downgrade a deliberately-installed session-aware
    /// bridge to static HTTP. The sentinel is version-keyed, so this step
    /// re-runs on every upgrade; without the guard that re-run rewrites the
    /// Claude Code MCP entry wholesale, silently disabling the per_session
    /// isolation the user opted into with `install-mcp --session-aware`.
    #[test]
    fn wiring_preserves_an_existing_session_aware_bridge() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let settings = data.path().join("claude-settings.json");
        std::fs::write(&settings, "{}").unwrap();
        let mcp = data.path().join("claude.json");
        std::fs::write(&mcp, SESSION_AWARE_BRIDGE).unwrap();

        let config = test_config(home.path(), data.path());
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(settings.clone()),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            &config.data_dir,
        );

        let mcp_json = std::fs::read_to_string(&mcp).unwrap();
        let entry: serde_json::Value = serde_json::from_str(&mcp_json).unwrap();
        let server = &entry["mcpServers"]["ai-memory"];
        assert_eq!(
            server["type"].as_str(),
            Some("stdio"),
            "auto-wire must keep the session-aware bridge, not downgrade it to http: {mcp_json}"
        );
        assert!(
            server["args"]
                .as_array()
                .is_some_and(|args| args.iter().any(|arg| arg == "mcp-bridge")),
            "the preserved entry must still be the mcp-bridge: {mcp_json}"
        );
        // The hooks still install, and the attempt is still recorded, so a plain
        // re-launch stays gated.
        assert!(
            wire_targets(
                &config,
                ManagedHarness::Claude,
                &overrides,
                &[],
                &config.data_dir
            )
            .unwrap()
            .sentinel
            .exists(),
            "the attempt must be recorded even when the MCP bridge is preserved"
        );
    }

    /// Under `--env CLAUDE_CONFIG_DIR` the guard reads the relocated
    /// `.claude.json` this launch writes, not the default one, so a bridge
    /// installed for that account is kept too.
    #[test]
    fn wiring_preserves_a_session_aware_bridge_in_the_relocated_home() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let data = ai_memory_test_support::tempdir_outside_any_checkout();
        let root = data.path().join("claude-home");
        std::fs::create_dir_all(&root).unwrap();
        let mcp = root.join(".claude.json");
        std::fs::write(&mcp, SESSION_AWARE_BRIDGE).unwrap();

        let config = test_config(home.path(), data.path());
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            confine_to: Some(data.path().to_path_buf()),
            ..WireOverrides::default()
        };
        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &env_pair("CLAUDE_CONFIG_DIR", &root),
            &config.data_dir,
        );

        let mcp_json = std::fs::read_to_string(&mcp).unwrap();
        let entry: serde_json::Value = serde_json::from_str(&mcp_json).unwrap();
        assert_eq!(
            entry["mcpServers"]["ai-memory"]["type"].as_str(),
            Some("stdio"),
            "the relocated session-aware bridge must be kept: {mcp_json}"
        );
        assert!(
            std::fs::read_to_string(root.join("settings.json"))
                .is_ok_and(|s| s.contains("ai-memory") || s.contains("ai_memory")),
            "the hooks still install in the relocated home"
        );
    }

    /// A kept session-aware Claude Code bridge gets the same repair hints as
    /// any other kept bridge: a moved binary and a server that changed are
    /// named with the file to edit (#3125, #3142). Control: an executable that
    /// exists and a matching server produce only the "keeping" line.
    #[test]
    fn a_kept_session_aware_bridge_names_a_missing_executable_and_another_server() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let mcp = data.path().join("claude.json");
        let bridge_exe = home.path().join("moved").join(if cfg!(windows) {
            "ai-memory.exe"
        } else {
            "ai-memory"
        });
        let write_bridge = |server_url: &str| {
            let entry = serde_json::json!({
                "mcpServers": {
                    "ai-memory": {
                        "type": "stdio",
                        "command": bridge_exe.to_string_lossy(),
                        "args": ["mcp-bridge", "--server-url", server_url]
                    }
                }
            });
            std::fs::write(&mcp, serde_json::to_string_pretty(&entry).unwrap()).unwrap();
        };
        let runtime_env = crate::config::RuntimeEnv::with_process_env_for_tests(&[(
            "HOME",
            home.path().to_str().unwrap(),
        )])
        .with_server_url_for_tests("https://memory.example.invalid");
        let config =
            Config::load_with_runtime_env(None, Some(data.path().to_path_buf()), runtime_env)
                .unwrap();
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(data.path().join("claude-settings.json")),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        let wiring_config = config.for_persistent_wiring();
        let notices = || {
            let targets = wire_targets(
                &config,
                ManagedHarness::Claude,
                &overrides,
                &[],
                data.path(),
            )
            .unwrap();
            let args = wire_installs(&wiring_config, targets, &overrides)
                .mcp
                .unwrap();
            kept_bridge_notices(&config, &wiring_config, ManagedHarness::Claude, &args)
                .expect("the session-aware bridge must be kept")
        };

        write_bridge("http://127.0.0.1:49374/mcp");
        let kept = notices();
        assert_eq!(kept.len(), 3, "{kept:#?}");
        assert!(
            kept[0].contains("keeping the existing session-aware"),
            "{kept:#?}"
        );
        assert!(
            kept[1].contains(&bridge_exe.display().to_string())
                && kept[1].contains(&mcp.display().to_string()),
            "a moved bridge binary must be named with the file to edit: {kept:#?}"
        );
        assert!(
            kept[2].contains("http://127.0.0.1:49374/mcp")
                && kept[2].contains("https://memory.example.invalid"),
            "a bridge to another server must be named: {kept:#?}"
        );

        std::fs::create_dir_all(bridge_exe.parent().unwrap()).unwrap();
        std::fs::write(&bridge_exe, "").unwrap();
        write_bridge("https://memory.example.invalid/mcp");
        let kept = notices();
        assert_eq!(
            kept.len(),
            1,
            "a healthy bridge only says it is kept: {kept:#?}"
        );
    }

    /// A harness with no installer support (Crush) is skipped before anything is
    /// written — no config touched, no sentinel churn.
    #[test]
    fn unsupported_harness_wires_nothing() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        ensure_wired_with(
            &config,
            ManagedHarness::Crush,
            &WireOverrides::default(),
            &[],
            &config.data_dir,
        );
        assert!(
            !autowire_state_dir(data.path()).exists(),
            "an unsupported harness must not create autowire state"
        );
    }

    /// A pre-existing sentinel means the harness config is never touched, even if
    /// the wiring logic were otherwise reached.
    #[test]
    fn a_present_sentinel_leaves_config_untouched() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let data = ai_memory_test_support::tempdir_outside_any_checkout();
        let config = test_config(home.path(), data.path());
        let settings = data.path().join("claude-settings.json");
        std::fs::write(&settings, r#"{"existingUserKey":1}"#).unwrap();
        let mcp = data.path().join("claude.json");
        std::fs::write(&mcp, r#"{"existingMcpKey":1}"#).unwrap();
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(settings.clone()),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        let sentinel = wire_targets(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            &config.data_dir,
        )
        .unwrap()
        .sentinel;
        std::fs::create_dir_all(sentinel.parent().unwrap()).unwrap();
        std::fs::write(&sentinel, b"").unwrap();

        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            &config.data_dir,
        );
        assert_eq!(
            std::fs::read_to_string(&settings).unwrap(),
            r#"{"existingUserKey":1}"#,
            "a present sentinel must short-circuit before any install"
        );
        assert_eq!(
            std::fs::read_to_string(&mcp).unwrap(),
            r#"{"existingMcpKey":1}"#,
            "a present sentinel must short-circuit before the MCP install"
        );
    }

    /// Clearing the auto-wire state (what `uninstall` does) makes the next
    /// launch wire again; `uninstall` and the gate must agree on the directory.
    #[test]
    fn clearing_autowire_state_rewires_the_next_launch() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let data = ai_memory_test_support::tempdir_outside_any_checkout();
        let config = test_config(home.path(), data.path());
        let settings = data.path().join("claude-settings.json");
        let mcp = data.path().join("claude.json");
        let user_settings = r#"{"existingUserKey":1}"#;
        let user_mcp = r#"{"existingMcpKey":1}"#;
        std::fs::write(&settings, user_settings).unwrap();
        std::fs::write(&mcp, user_mcp).unwrap();
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(settings.clone()),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            &config.data_dir,
        );

        // The wiring is removed by hand; the sentinel alone keeps it that way.
        std::fs::write(&settings, user_settings).unwrap();
        std::fs::write(&mcp, user_mcp).unwrap();
        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            &config.data_dir,
        );
        assert_eq!(std::fs::read_to_string(&mcp).unwrap(), user_mcp);

        // Moving the state aside is, for the gate, the same as clearing it.
        std::fs::rename(
            autowire_state_dir(data.path()),
            data.path().join("cleared-autowire-state"),
        )
        .unwrap();
        ensure_wired_with(
            &config,
            ManagedHarness::Claude,
            &overrides,
            &[],
            &config.data_dir,
        );
        assert!(
            std::fs::read_to_string(&settings)
                .is_ok_and(|s| s.contains("ai-memory") || s.contains("ai_memory"))
        );
        assert!(std::fs::read_to_string(&mcp).is_ok_and(|s| s.contains("ai-memory")));
    }

    /// The version-keyed auto-wire re-runs `install-mcp` after every
    /// upgrade; for Codex that re-apply keeps the keys the user set on
    /// ai-memory's own entry, `enabled = false` included (#3152).
    #[test]
    fn autowire_keeps_user_keys_on_the_codex_entry() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config = test_config(home.path(), data.path());
        let hooks = data.path().join("codex-hooks.json");
        let mcp = data.path().join("codex-config.toml");
        std::fs::write(
            &mcp,
            "# memory\n\
             [mcp_servers.ai-memory]\n\
             command = \"/usr/local/bin/ai-memory\"\n\
             args = [\"mcp-bridge\"]\n\
             startup_timeout_sec = 30\n\
             tool_timeout_sec = 120\n\
             enabled = false\n\
             enabled_tools = [\"memory_query\"]\n",
        )
        .unwrap();
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(hooks),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        ensure_wired_with(
            &config,
            ManagedHarness::Codex,
            &overrides,
            &[],
            &config.data_dir,
        );
        let out = std::fs::read_to_string(&mcp).unwrap();
        let doc: toml_edit::DocumentMut = out.parse().unwrap();
        let entry = &doc["mcp_servers"]["ai-memory"];
        assert!(
            entry.get("url").is_some(),
            "the entry must be rewired:\n{out}"
        );
        assert!(entry.get("command").is_none(), "{out}");
        assert_eq!(entry["startup_timeout_sec"].as_integer(), Some(30), "{out}");
        assert_eq!(entry["tool_timeout_sec"].as_integer(), Some(120), "{out}");
        assert_eq!(entry["enabled"].as_bool(), Some(false), "{out}");
        assert!(entry.get("enabled_tools").is_some(), "{out}");
        assert!(
            out.starts_with("# memory\n[mcp_servers.ai-memory]\n"),
            "{out}"
        );
    }

    #[test]
    fn autowire_honors_bearer_token_file_over_ambient_env_token() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let token_file = home.path().join("agentes.token");
        std::fs::write(&token_file, "agent-api-key\n").unwrap();
        let config_path = data.path().join("config.toml");
        std::fs::write(
            &config_path,
            format!(
                "server_url = \"https://memory.example.invalid\"\n\n[auth]\nbearer_token_file = {:?}\n",
                token_file.display().to_string()
            ),
        )
        .unwrap();

        let runtime_env = crate::config::RuntimeEnv::with_process_env_for_tests(&[(
            "HOME",
            home.path().to_str().unwrap(),
        )])
        .with_auth_token_for_tests("root-admin-token");
        let config = Config::load_with_runtime_env(
            Some(&config_path),
            Some(data.path().to_path_buf()),
            runtime_env,
        )
        .unwrap();
        assert_eq!(
            config.auth.bearer_token.as_deref(),
            Some("root-admin-token"),
            "session itself keeps the explicit env override"
        );

        let hooks = data.path().join("hooks.json");
        let mcp = data.path().join("mcp_config.json");
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(hooks.clone()),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        ensure_wired_with(
            &config,
            ManagedHarness::Antigravity,
            &overrides,
            &[],
            data.path(),
        );

        let mcp_json = std::fs::read_to_string(&mcp).unwrap();
        assert!(
            mcp_json.contains("mcp-bridge"),
            "MCP config must route through mcp-bridge when bearer_token_file is set: {mcp_json}"
        );
        assert!(
            !mcp_json.contains("root-admin-token"),
            "ambient env token must not be written into mcp_config.json: {mcp_json}"
        );
        assert!(
            !mcp_json.contains("agent-api-key"),
            "bearer_token_file secret must not be written inline into mcp_config.json: {mcp_json}"
        );
        let hooks_json = std::fs::read_to_string(&hooks).unwrap();
        assert!(
            !hooks_json.contains("root-admin-token"),
            "ambient env token must not leak into hooks.json: {hooks_json}"
        );
        assert_eq!(
            std::fs::read_to_string(crate::config::hook_auth_token_path_in(data.path())).unwrap(),
            "agent-api-key",
            "autowire must persist the bearer_token_file credential, not the ambient env token"
        );
        assert_eq!(
            std::fs::read_to_string(crate::config::hook_auth_header_path_in(data.path())).unwrap(),
            "Authorization: Bearer agent-api-key\n",
            "autowire must persist auth-header from bearer_token_file, not the ambient env token"
        );
    }

    /// #2763 edge: when `AI_MEMORY_SERVER_URL` also comes from the launch
    /// environment, the env URL and env token are one pair. Swapping in the
    /// token file would persist a credential for a server it was not issued
    /// for, so auto-wiring keeps the env token.
    #[test]
    fn autowire_keeps_the_env_token_when_the_env_also_names_the_server() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let token_file = home.path().join("agentes.token");
        std::fs::write(&token_file, "agent-api-key\n").unwrap();
        let config_path = data.path().join("config.toml");
        std::fs::write(
            &config_path,
            format!(
                "server_url = \"https://memory.example.invalid\"\n\n[auth]\nbearer_token_file = {:?}\n",
                token_file.display().to_string()
            ),
        )
        .unwrap();

        let runtime_env = crate::config::RuntimeEnv::with_process_env_for_tests(&[(
            "HOME",
            home.path().to_str().unwrap(),
        )])
        .with_auth_token_for_tests("other-server-token")
        .with_server_url_for_tests("https://other.example.invalid");
        let config = Config::load_with_runtime_env(
            Some(&config_path),
            Some(data.path().to_path_buf()),
            runtime_env,
        )
        .unwrap();

        let hooks = data.path().join("hooks.json");
        let mcp = data.path().join("mcp_config.json");
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(hooks.clone()),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        ensure_wired_with(
            &config,
            ManagedHarness::Antigravity,
            &overrides,
            &[],
            data.path(),
        );

        assert_eq!(
            std::fs::read_to_string(crate::config::hook_auth_token_path_in(data.path())).unwrap(),
            "other-server-token",
            "the env server URL keeps its env token"
        );
        assert_eq!(
            std::fs::read_to_string(crate::config::hook_auth_header_path_in(data.path())).unwrap(),
            "Authorization: Bearer other-server-token\n"
        );
        let hooks_json = std::fs::read_to_string(&hooks).unwrap();
        assert!(
            hooks_json.contains("https://other.example.invalid"),
            "{hooks_json}"
        );
        let mcp_json = std::fs::read_to_string(&mcp).unwrap();
        assert!(
            !mcp_json.contains("agent-api-key"),
            "the token file must not be paired with the env server: {mcp_json}"
        );
    }

    #[test]
    fn autowire_without_bearer_token_file_still_wires_env_token_control() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let config_path = data.path().join("config.toml");
        std::fs::write(
            &config_path,
            "server_url = \"https://memory.example.invalid\"\n",
        )
        .unwrap();

        let runtime_env = crate::config::RuntimeEnv::with_process_env_for_tests(&[(
            "HOME",
            home.path().to_str().unwrap(),
        )])
        .with_auth_token_for_tests("inline-env-token");
        let config = Config::load_with_runtime_env(
            Some(&config_path),
            Some(data.path().to_path_buf()),
            runtime_env,
        )
        .unwrap();

        let hooks = data.path().join("hooks.json");
        let mcp = data.path().join("mcp_config.json");
        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(hooks),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        ensure_wired_with(
            &config,
            ManagedHarness::Antigravity,
            &overrides,
            &[],
            data.path(),
        );

        assert_eq!(
            std::fs::read_to_string(crate::config::hook_auth_token_path_in(data.path())).unwrap(),
            "inline-env-token"
        );
        assert!(std::fs::read_to_string(&mcp).unwrap().contains("ai-memory"));
    }

    /// An existing `mcp-bridge --no-session-id` entry (for example written on
    /// the host under `[auth].bearer_token_file`) must not be downgraded to a
    /// static HTTP entry carrying an inline env token when auto-wiring runs
    /// with `AI_MEMORY_SERVER_URL` + `AI_MEMORY_AUTH_TOKEN` (or inside an
    /// ephemeral jail private home).
    #[test]
    fn autowire_preserves_existing_mcp_bridge_when_env_token_would_downgrade_to_http() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let mcp = data.path().join("mcp_config.json");
        let hooks = data.path().join("hooks.json");
        // Use a platform-absolute binary path so `is_bridge_command` matches on
        // Windows as well as Unix (a POSIX `/usr/local/bin/...` path is not
        // `Path::is_absolute()` on Windows).
        let bridge_exe = home.path().join("bin").join(if cfg!(windows) {
            "ai-memory.exe"
        } else {
            "ai-memory"
        });
        let existing_bridge = serde_json::json!({
            "mcpServers": {
                "ai-memory": {
                    "command": bridge_exe.to_string_lossy(),
                    "args": [
                        "mcp-bridge",
                        "--no-session-id",
                        "--server-url",
                        "https://memory.example.invalid/mcp"
                    ],
                    "timeout": 5000
                }
            }
        });
        let before = serde_json::to_string_pretty(&existing_bridge).unwrap();
        std::fs::write(&mcp, &before).unwrap();

        let runtime_env = crate::config::RuntimeEnv::with_process_env_for_tests(&[(
            "HOME",
            home.path().to_str().unwrap(),
        )])
        .with_auth_token_for_tests("jail-aim-token")
        .with_server_url_for_tests("https://memory.example.invalid");
        let config =
            Config::load_with_runtime_env(None, Some(data.path().to_path_buf()), runtime_env)
                .unwrap();

        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(hooks),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        ensure_wired_with(
            &config,
            ManagedHarness::Antigravity,
            &overrides,
            &[],
            data.path(),
        );

        let after = std::fs::read_to_string(&mcp).unwrap();
        assert_eq!(
            after, before,
            "autowire must keep the existing mcp-bridge entry instead of rewriting it: {after}"
        );
        assert!(
            !after.contains("jail-aim-token"),
            "env token must not be written inline over an existing mcp-bridge entry: {after}"
        );
        assert!(
            !after.contains("serverUrl"),
            "existing mcp-bridge must not be downgraded to static HTTP: {after}"
        );
    }

    #[test]
    fn wiring_is_pending_on_the_host_until_this_versions_sentinel_exists() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let runtime_env = crate::config::RuntimeEnv::with_process_env_for_tests(&[(
            "HOME",
            home.path().to_str().unwrap(),
        )]);
        let config =
            Config::load_with_runtime_env(None, Some(data.path().to_path_buf()), runtime_env)
                .unwrap();
        let cwd = home.path().join("repo");
        assert!(wiring_pending_on_host(
            &config,
            ManagedHarness::Antigravity,
            &cwd
        ));
        let env = crate::commands::run::EffectiveChildEnv::from_runtime(&config.runtime_env);
        let targets = wire_targets_with_env(
            &config,
            ManagedHarness::Antigravity,
            &WireOverrides::default(),
            &[],
            &env,
            &cwd,
        )
        .unwrap();
        write_sentinel(&targets.sentinel);
        assert!(!wiring_pending_on_host(
            &config,
            ManagedHarness::Antigravity,
            &cwd
        ));
    }

    /// Control for [`autowire_preserves_existing_mcp_bridge_when_env_token_would_downgrade_to_http`]:
    /// an anonymous install (no token file, no env token) renders no inline
    /// secret, so the version-keyed re-wire must still repair a stale bridge
    /// entry (moved binary, changed server URL).
    #[test]
    fn autowire_refreshes_existing_mcp_bridge_on_anonymous_install() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let mcp = data.path().join("mcp_config.json");
        let hooks = data.path().join("hooks.json");
        let old_bridge_exe = home.path().join("old-bin").join(if cfg!(windows) {
            "ai-memory.exe"
        } else {
            "ai-memory"
        });
        let existing_bridge = serde_json::json!({
            "mcpServers": {
                "ai-memory": {
                    "command": old_bridge_exe.to_string_lossy(),
                    "args": [
                        "mcp-bridge",
                        "--no-session-id",
                        "--server-url",
                        "https://old.memory.example.invalid/mcp"
                    ],
                    "timeout": 5000
                }
            }
        });
        std::fs::write(
            &mcp,
            serde_json::to_string_pretty(&existing_bridge).unwrap(),
        )
        .unwrap();

        let runtime_env = crate::config::RuntimeEnv::with_process_env_for_tests(&[(
            "HOME",
            home.path().to_str().unwrap(),
        )])
        .with_server_url_for_tests("https://new.memory.example.invalid");
        let config =
            Config::load_with_runtime_env(None, Some(data.path().to_path_buf()), runtime_env)
                .unwrap();

        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(hooks),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        ensure_wired_with(
            &config,
            ManagedHarness::Antigravity,
            &overrides,
            &[],
            data.path(),
        );

        let after = std::fs::read_to_string(&mcp).unwrap();
        assert!(
            after.contains("https://new.memory.example.invalid/mcp"),
            "anonymous install must still refresh a stale bridge entry: {after}"
        );
        assert!(
            !after.contains("old.memory.example.invalid"),
            "stale bridge URL must be replaced: {after}"
        );
    }

    /// Control for [`autowire_preserves_existing_mcp_bridge_when_env_token_would_downgrade_to_http`]:
    /// when `[auth].bearer_token_file` is configured, auto-wiring still emits
    /// `mcp-bridge --no-session-id` without an inline token, so an upgrade or
    /// URL change refreshes the existing bridge entry normally.
    #[test]
    fn autowire_refreshes_existing_mcp_bridge_when_bearer_token_file_is_configured() {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let token_file = home.path().join("root.token");
        std::fs::write(&token_file, "root-file-token\n").unwrap();
        let config_path = data.path().join("config.toml");
        std::fs::write(
            &config_path,
            format!(
                "server_url = \"https://new.memory.example.invalid\"\n\n[auth]\nbearer_token_file = {:?}\n",
                token_file.display().to_string()
            ),
        )
        .unwrap();

        let mcp = data.path().join("mcp_config.json");
        let hooks = data.path().join("hooks.json");
        let old_bridge_exe = home.path().join("old-bin").join(if cfg!(windows) {
            "ai-memory.exe"
        } else {
            "ai-memory"
        });
        let existing_bridge = serde_json::json!({
            "mcpServers": {
                "ai-memory": {
                    "command": old_bridge_exe.to_string_lossy(),
                    "args": [
                        "mcp-bridge",
                        "--no-session-id",
                        "--server-url",
                        "https://old.memory.example.invalid/mcp"
                    ],
                    "timeout": 5000
                }
            }
        });
        std::fs::write(
            &mcp,
            serde_json::to_string_pretty(&existing_bridge).unwrap(),
        )
        .unwrap();

        let runtime_env = crate::config::RuntimeEnv::with_process_env_for_tests(&[(
            "HOME",
            home.path().to_str().unwrap(),
        )]);
        let mut config = Config::load_with_runtime_env(
            Some(&config_path),
            Some(data.path().to_path_buf()),
            runtime_env,
        )
        .unwrap();
        // Pin the URL on the loaded config so an ambient `AI_MEMORY_SERVER_URL`
        // in the test runner's shell does not override the fixture's URL.
        config.server_url = "https://new.memory.example.invalid".into();

        let overrides = WireOverrides {
            hooks_dir: Some(repo_hooks()),
            hooks_config_file: Some(hooks),
            mcp_config_file: Some(mcp.clone()),
            ..WireOverrides::default()
        };
        ensure_wired_with(
            &config,
            ManagedHarness::Antigravity,
            &overrides,
            &[],
            data.path(),
        );

        let after = std::fs::read_to_string(&mcp).unwrap();
        assert!(
            after.contains("mcp-bridge") && after.contains("--no-session-id"),
            "refreshed entry must stay on mcp-bridge: {after}"
        );
        assert!(
            after.contains("https://new.memory.example.invalid/mcp"),
            "token-file auto-wiring must still refresh the bridge URL on upgrade: {after}"
        );
        assert!(
            !after.contains("root-file-token"),
            "bearer_token_file secret must never be written into mcp_config.json: {after}"
        );
    }
}
