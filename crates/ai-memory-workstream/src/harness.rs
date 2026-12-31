//! Native command planning without filtering harness arguments.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use ai_memory_core::AgentKind;
use anyhow::{Result, anyhow, bail};
use uuid::Uuid;

/// OpenCode's incompatible major-version contracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenCodeDialect {
    /// OpenCode 1 plugin, MCP, and transcript contracts.
    V1,
    /// OpenCode 2 plugin, MCP, and transcript contracts.
    V2,
}

impl OpenCodeDialect {
    /// Parse an OpenCode `--version` response without guessing an unknown major.
    pub fn parse_version_output(output: &str) -> Result<Self> {
        let mut versions = output
            .split_ascii_whitespace()
            .filter_map(parse_semver_major);
        let major = versions
            .next()
            .ok_or_else(|| anyhow!("OpenCode returned no strict semantic version"))?;
        if versions.next().is_some() {
            bail!("OpenCode returned multiple semantic versions");
        }
        match major {
            1 => Ok(Self::V1),
            2 => Ok(Self::V2),
            other => bail!(
                "OpenCode major {other} is not supported; upgrade ai-memory before using this OpenCode version"
            ),
        }
    }

    /// Numeric major used in persisted compatibility keys.
    #[must_use]
    pub const fn major(self) -> u8 {
        match self {
            Self::V1 => 1,
            Self::V2 => 2,
        }
    }

    /// Managed harness carrying this dialect through launch and transcript IO.
    #[must_use]
    pub const fn harness(self) -> ManagedHarness {
        match self {
            Self::V1 => ManagedHarness::OpenCode,
            Self::V2 => ManagedHarness::OpenCode2,
        }
    }
}

fn parse_semver_major(raw: &str) -> Option<u64> {
    let trimmed =
        raw.trim_matches(|character: char| matches!(character, '(' | ')' | '[' | ']' | ',' | ';'));
    let token = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let (without_build, build) = token
        .split_once('+')
        .map_or((token, None), |(core, build)| (core, Some(build)));
    if without_build.contains('+')
        || build.is_some_and(|value| !valid_semver_identifiers(value, false))
    {
        return None;
    }
    let (core, prerelease) = without_build
        .split_once('-')
        .map_or((without_build, None), |(core, prerelease)| {
            (core, Some(prerelease))
        });
    if prerelease.is_some_and(|value| !valid_semver_identifiers(value, true)) {
        return None;
    }
    let mut parts = core.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    let patch = parts.next()?;
    if parts.next().is_some()
        || !valid_semver_number(major)
        || !valid_semver_number(minor)
        || !valid_semver_number(patch)
    {
        return None;
    }
    major.parse().ok()
}

fn valid_semver_number(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && (value == "0" || !value.starts_with('0'))
}

fn valid_semver_identifiers(value: &str, reject_leading_zero_numeric: bool) -> bool {
    !value.is_empty()
        && value.split('.').all(|identifier| {
            !identifier.is_empty()
                && identifier
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                && (!reject_leading_zero_numeric
                    || !identifier.bytes().all(|byte| byte.is_ascii_digit())
                    || identifier.len() == 1
                    || !identifier.starts_with('0'))
        })
}

/// Native transcript support available to recovery and backfill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptCapability {
    /// The native store can export a normalized visible-event transcript.
    Export,
    /// Recovery can only rely on lifecycle events retained in the hook spool.
    /// A live run may still import the transcript: it needs no exact end bound.
    SpoolOnly,
}

/// Harnesses with native-session and transcript adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedHarness {
    /// Anthropic Claude Code.
    Claude,
    /// OpenAI Codex CLI.
    Codex,
    /// OpenCode.
    OpenCode,
    /// Legacy force-V2 compatibility spelling (`opencode2` executable).
    /// Shares the generic OpenCode config dir, session store, and agent kind;
    /// only the executable selection and skipped version probe differ.
    OpenCode2,
    /// Pi coding agent.
    Pi,
    /// Charmbracelet Crush.
    Crush,
    /// Oh My Pi.
    Omp,
    /// Moonshot AI Kimi Code.
    Kimi,
    /// Command Code CLI.
    CommandCode,
    /// Amazon Kiro CLI (v2 engine).
    Kiro,
    /// Amazon Kiro CLI (v3 engine).
    KiroV3,
    /// Grok Build CLI (xAI).
    Grok,
    /// Google Antigravity CLI (`agy`).
    Antigravity,
    /// GitHub Copilot CLI (`copilot`).
    Copilot,
    /// Google Gemini CLI (`gemini`).
    Gemini,
    /// Qwen Code (`qwen`).
    Qwen,
    /// JetBrains Junie CLI (`junie`).
    Junie,
}

impl ManagedHarness {
    /// Parse the user-facing command name.
    #[must_use]
    pub fn from_name(value: &str) -> Option<Self> {
        match value {
            "claude" | "claude-code" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "opencode" | "open-code" => Some(Self::OpenCode),
            "opencode2" | "opencode-v2" | "open-code2" => Some(Self::OpenCode2),
            "pi" => Some(Self::Pi),
            "crush" => Some(Self::Crush),
            "omp" | "oh-my-pi" => Some(Self::Omp),
            "kimi" | "kimi-code" | "kimi-cli" => Some(Self::Kimi),
            "command-code" | "commandcode" | "cmdc" | "cmd" => Some(Self::CommandCode),
            "kiro" | "kiro-cli" => Some(Self::Kiro),
            "grok" | "grok-build" => Some(Self::Grok),
            "antigravity" | "antigravity-cli" | "agy" => Some(Self::Antigravity),
            "copilot" | "copilot-cli" => Some(Self::Copilot),
            "gemini" | "gemini-cli" => Some(Self::Gemini),
            "qwen" | "qwen-code" | "qwencode" => Some(Self::Qwen),
            "junie" | "junie-cli" => Some(Self::Junie),
            _ => None,
        }
    }

    /// Recovery capability of this harness's native session store.
    #[must_use]
    pub const fn transcript_capability(self) -> TranscriptCapability {
        match self {
            Self::Antigravity => TranscriptCapability::SpoolOnly,
            _ => TranscriptCapability::Export,
        }
    }

    /// Whether the harness has no native session-end hook, so its sessions
    /// stay open until `ai-memory finalize-session` runs (docs/support-matrix.md).
    #[must_use]
    pub const fn lacks_session_end_hook(self) -> bool {
        matches!(
            self,
            Self::CommandCode | Self::Kiro | Self::KiroV3 | Self::Antigravity
        )
    }

    /// Core agent kind used on the wire and in storage.
    #[must_use]
    pub const fn agent_kind(self) -> AgentKind {
        match self {
            Self::Claude => AgentKind::ClaudeCode,
            Self::Codex => AgentKind::Codex,
            Self::OpenCode | Self::OpenCode2 => AgentKind::OpenCode,
            Self::Pi => AgentKind::Pi,
            Self::Crush => AgentKind::Crush,
            Self::Omp => AgentKind::Omp,
            Self::Kimi => AgentKind::KimiCode,
            Self::CommandCode => AgentKind::CommandCode,
            Self::Kiro | Self::KiroV3 => AgentKind::KiroCli,
            Self::Grok => AgentKind::Grok,
            Self::Antigravity => AgentKind::AntigravityCli,
            Self::Copilot => AgentKind::CopilotCli,
            Self::Gemini => AgentKind::GeminiCli,
            Self::Qwen => AgentKind::QwenCode,
            Self::Junie => AgentKind::Junie,
        }
    }

    /// Default executable resolved through `PATH`.
    #[must_use]
    pub const fn executable(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::OpenCode2 => "opencode2",
            Self::Pi => "pi",
            Self::Crush => "crush",
            Self::Omp => "omp",
            Self::Kimi => "kimi",
            Self::CommandCode => {
                if cfg!(windows) {
                    "cmdc"
                } else {
                    "command-code"
                }
            }
            Self::Kiro | Self::KiroV3 => "kiro-cli",
            Self::Grok => "grok",
            Self::Antigravity => "agy",
            Self::Copilot => "copilot",
            Self::Gemini => "gemini",
            Self::Qwen => "qwen",
            Self::Junie => "junie",
        }
    }

    /// Stable user-facing name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::OpenCode2 => "opencode2",
            Self::Pi => "pi",
            Self::Crush => "crush",
            Self::Omp => "omp",
            Self::Kimi => "kimi",
            Self::CommandCode => "command-code",
            Self::Kiro => "kiro",
            Self::KiroV3 => "kiro-v3",
            Self::Grok => "grok",
            Self::Antigravity => "antigravity",
            Self::Copilot => "copilot",
            Self::Gemini => "gemini",
            Self::Qwen => "qwen",
            Self::Junie => "junie",
        }
    }
}

/// Whether a Kiro CLI invocation targets an agent engine other than the
/// default v2 engine — `--v3`, `--mode` (a v3-only option), or an
/// `--agent-engine` value that is not `v2` (the `chat` subcommand's
/// engine selector, verified on kiro-cli 2.16.2).
///
/// Kiro v3 sessions live in a separate id space and cannot be resumed by
/// the v2 engine (nor vice versa). Unknown non-v2 engines pass through rather
/// than being assigned to a known adapter.
#[must_use]
pub fn kiro_selects_non_default_engine(args: &[OsString]) -> bool {
    if has_flag(args, &["--v3", "--mode"]) {
        return true;
    }
    if !has_flag(args, &["--agent-engine"]) {
        return false;
    }
    flag_value(args, &["--agent-engine"]).as_deref() != Some("v2")
}

/// Whether Kiro CLI arguments explicitly select the v3 engine.
///
/// `--mode` is v3-only. An unknown `--agent-engine` value is not treated as
/// v3: callers leave such invocations in passthrough mode instead of guessing
/// which incompatible session store they use.
#[must_use]
pub fn kiro_selects_v3_engine(args: &[OsString]) -> bool {
    has_flag(args, &["--v3", "--mode"])
        || flag_value(args, &["--agent-engine"]).as_deref() == Some("v3")
}

/// Whether Kiro CLI arguments explicitly select the v2 engine.
///
/// Kiro CLI documents both `--v2` and `chat --agent-engine v2`:
/// <https://kiro.dev/docs/cli/agent-harness/>.
#[must_use]
pub fn kiro_selects_v2_engine(args: &[OsString]) -> bool {
    has_flag(args, &["--v2"]) || flag_value(args, &["--agent-engine"]).as_deref() == Some("v2")
}

/// Exact Kiro session id supplied through `--resume-id`, when present.
#[must_use]
pub fn kiro_explicit_session_id(args: &[OsString]) -> Option<String> {
    flag_value(args, &["--resume-id"])
}

/// Whether the planned native invocation participates in session continuity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    /// Interactive or persisted native session.
    Session,
    /// Native utility/subcommand or explicitly ephemeral invocation. Arguments
    /// are still passed through and repository state is still checkpointed.
    Passthrough,
}

/// Fully constructed native process invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    /// Executable name/path.
    pub program: OsString,
    /// Native argument vector. User arguments retain byte/order identity.
    pub args: Vec<OsString>,
    /// Session id known before launch (generated, linked, or explicit).
    pub expected_session_id: Option<String>,
    /// Native transcript root resolved from explicit arguments or environment.
    pub session_dir: Option<PathBuf>,
    /// Session-bearing versus utility invocation.
    pub mode: LaunchMode,
}

/// Build the transparent resume/create command for one harness.
///
/// User arguments are never validated or rewritten. Adapter-owned session
/// selectors are inserted only when the invocation is session-bearing and the
/// user did not provide an explicit native selector.
pub fn build_launch_plan(
    harness: ManagedHarness,
    executable: Option<OsString>,
    native_args: Vec<OsString>,
    linked_session_id: Option<&str>,
) -> Result<LaunchPlan> {
    build_launch_plan_with_env(
        harness,
        executable,
        native_args,
        linked_session_id,
        &[],
        None,
    )
}

/// Where a launch runs: the home the harness resolves `~` against and the
/// directory it starts in.
#[derive(Debug, Clone, Copy)]
pub struct LaunchRoots<'a> {
    /// The native home.
    pub home: &'a Path,
    /// The harness's working directory.
    pub cwd: &'a Path,
}

/// [`build_launch_plan`] with `--env`/`--env-file` overrides layered in front
/// of the real process environment for native session-store resolution
/// (e.g. `CLAUDE_CONFIG_DIR`).
///
/// A launch's own environment overrides must be visible here, not only to the
/// spawned child: `ai-memory run` resolves the native transcript root from
/// this same variable, so a caller-scoped override that only reached the
/// child process would make the two disagree about where the session lives
/// (see the `CLAUDE_CONFIG_DIR` note in `docs/managed-workstreams.md`).
///
/// `roots` name the native home and the launch directory. Crush needs both
/// (see [`crush_data_dir`]); OMP needs the home for profiles, `PI_CONFIG_DIR`
/// and XDG session storage. Without roots, these stores fall back to the
/// adapter's default root.
pub fn build_launch_plan_with_env(
    harness: ManagedHarness,
    executable: Option<OsString>,
    native_args: Vec<OsString>,
    linked_session_id: Option<&str>,
    env_overrides: &[(String, String)],
    roots: Option<LaunchRoots<'_>>,
) -> Result<LaunchPlan> {
    let get = |name: &str| {
        env_overrides
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| OsString::from(value))
            .or_else(|| std::env::var_os(name))
    };
    build_launch_plan_with_env_lookup(
        harness,
        executable,
        native_args,
        linked_session_id,
        get,
        roots,
    )
}

/// Build a launch plan from one caller-owned environment snapshot.
pub fn build_launch_plan_with_env_lookup(
    harness: ManagedHarness,
    executable: Option<OsString>,
    native_args: Vec<OsString>,
    linked_session_id: Option<&str>,
    get: impl Fn(&str) -> Option<OsString> + Copy,
    roots: Option<LaunchRoots<'_>>,
) -> Result<LaunchPlan> {
    let program = executable.unwrap_or_else(|| OsString::from(harness.executable()));
    let mut args = native_args;
    let session_dir = match harness {
        ManagedHarness::Pi | ManagedHarness::Omp => flag_path(&args, &["--session-dir"]),
        ManagedHarness::Crush => flag_path(&args, &["--data-dir", "-D"]),
        // The store can also move through Qwen Code's settings files, which
        // are read against the launch checkout.
        ManagedHarness::Qwen => {
            roots.and_then(|roots| qwen_session_dir(roots.cwd, roots.home, get))
        }
        _ => None,
    }
    .or_else(|| {
        let omp_profile = match harness {
            ManagedHarness::Omp => omp_profile_flag(&args),
            _ => None,
        };
        environment_session_dir_with(
            harness,
            roots.map(|roots| roots.home),
            omp_profile.as_deref(),
            get,
        )
    })
    .or_else(|| match (harness, roots) {
        (ManagedHarness::Crush, Some(roots)) => Some(crush_data_dir(roots.cwd, roots.home, get)),
        _ => None,
    });
    let mut expected = explicit_session_id(harness, &args);
    for id in expected.as_deref().into_iter().chain(linked_session_id) {
        ai_memory_core::NativeSessionIdentity::parse(id, &ai_memory_core::Sanitizer::builtin())?;
    }
    // Command Code, Copilot, Gemini, and Qwen also resolve a session name,
    // index, or keyword (`latest`) on `--resume`, or open a picker for a bare
    // one; only an exact UUID identifies the
    // session before launch. Claude's `--resume` also takes a session name or a
    // transcript path, while its `--session-id` names the id itself and stays
    // subject to the identity check in `run`.
    let claude_resume =
        harness == ManagedHarness::Claude && flag_value(&args, &["--resume", "-r"]).is_some();
    if claude_resume
        || matches!(
            harness,
            ManagedHarness::CommandCode
                | ManagedHarness::Copilot
                | ManagedHarness::Gemini
                | ManagedHarness::Qwen
        )
    {
        expected = expected.filter(|value| Uuid::parse_str(value).is_ok());
    }
    let mode = launch_mode(harness, &args);
    if mode == LaunchMode::Session
        && harness == ManagedHarness::KiroV3
        && !kiro_selects_v3_engine(&args)
    {
        args.insert(0, OsString::from("--v3"));
    }
    if mode == LaunchMode::Session && !has_native_session_selector(harness, &args) {
        match harness {
            ManagedHarness::Claude => {
                let id = linked_session_id
                    .map(str::to_owned)
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                if linked_session_id.is_some() {
                    args.extend([OsString::from("--resume"), OsString::from(&id)]);
                } else {
                    args.extend([OsString::from("--session-id"), OsString::from(&id)]);
                }
                expected = Some(id);
            }
            ManagedHarness::Codex => {
                if let Some(id) = linked_session_id {
                    let noninteractive = codex_exec(&args);
                    let mut resumed = if noninteractive {
                        vec![
                            OsString::from("exec"),
                            OsString::from("resume"),
                            OsString::from(id),
                        ]
                    } else {
                        vec![OsString::from("resume"), OsString::from(id)]
                    };
                    resumed.extend(args.into_iter().skip(usize::from(noninteractive)));
                    args = resumed;
                    expected = Some(id.to_string());
                }
            }
            ManagedHarness::OpenCode | ManagedHarness::OpenCode2 => {
                if let Some(id) = linked_session_id {
                    if first_arg_is(&args, "run") {
                        args.insert(1, OsString::from(id));
                        args.insert(1, OsString::from("--session"));
                    } else {
                        args.insert(0, OsString::from(id));
                        args.insert(0, OsString::from("--session"));
                    }
                    expected = Some(id.to_string());
                }
            }
            ManagedHarness::Pi => {
                let id = linked_session_id
                    .map(str::to_owned)
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let selector = if linked_session_id.is_some() {
                    "--session"
                } else {
                    "--session-id"
                };
                args.extend([OsString::from(selector), OsString::from(&id)]);
                expected = Some(id);
            }
            ManagedHarness::Crush => {
                if let Some(id) = linked_session_id {
                    args.insert(0, OsString::from(id));
                    args.insert(0, OsString::from("--session"));
                    expected = Some(id.to_string());
                }
            }
            ManagedHarness::Omp => {
                if let Some(id) = linked_session_id {
                    args.push(OsString::from(format!("--resume={id}")));
                    expected = Some(id.to_string());
                }
            }
            ManagedHarness::Kimi => {
                // Kimi accepts no caller-chosen id for a fresh session, so
                // only a linked resume injects a selector. `--session <id>`
                // goes at the end: it is a commander option (position-free)
                // and user arguments are never reordered. The fresh session is
                // linked by the user-prompt hook or discovered post-exit.
                if let Some(id) = linked_session_id {
                    args.extend([OsString::from("--session"), OsString::from(id)]);
                    expected = Some(id.to_string());
                }
            }
            ManagedHarness::CommandCode => {
                // Command Code assigns UUIDs to fresh sessions. Use its exact
                // session selector for a linked resume; a fresh session is
                // discovered from the versioned transcript header after exit.
                if let Some(id) = linked_session_id {
                    args.extend([OsString::from("--session"), OsString::from(id)]);
                    expected = Some(id.to_string());
                }
            }
            ManagedHarness::Kiro | ManagedHarness::KiroV3 => {
                // Both engines assign ids to fresh sessions. A linked session
                // can be selected exactly after its engine-specific store has
                // been validated; a fresh one is discovered after exit.
                if let Some(id) = linked_session_id {
                    args.extend([OsString::from("--resume-id"), OsString::from(id)]);
                    expected = Some(id.to_string());
                }
            }
            ManagedHarness::Grok => {
                let id = linked_session_id
                    .map(str::to_owned)
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let selector = if linked_session_id.is_some() {
                    "--resume"
                } else {
                    "--session-id"
                };
                args.extend([OsString::from(selector), OsString::from(&id)]);
                expected = Some(id);
            }
            ManagedHarness::Antigravity => {
                // `agy` accepts no caller-chosen id for a fresh conversation,
                // so only a linked resume injects a selector. The fresh
                // conversation is linked by the hooks or discovered from the
                // conversation store after exit.
                if let Some(id) = linked_session_id {
                    args.extend([OsString::from("--conversation"), OsString::from(id)]);
                    expected = Some(id.to_string());
                }
            }
            ManagedHarness::Copilot => {
                // `--session-id` officially sets the UUID of a new session.
                // A linked id uses `--resume=<id>`: the `=` form keeps the
                // optional-value option from consuming a following argument,
                // and a missing session fails instead of being created anew.
                if let Some(id) = linked_session_id {
                    args.push(OsString::from(format!("--resume={id}")));
                    expected = Some(id.to_string());
                } else {
                    let id = Uuid::new_v4().to_string();
                    args.extend([OsString::from("--session-id"), OsString::from(&id)]);
                    expected = Some(id);
                }
            }
            ManagedHarness::Gemini => {
                // Gemini CLI accepts a caller-chosen UUID on `--session-id` for
                // a fresh session and resumes an existing session with
                // `--resume <id>`.
                let id = linked_session_id
                    .map(str::to_owned)
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let selector = if linked_session_id.is_some() {
                    "--resume"
                } else {
                    "--session-id"
                };
                args.extend([OsString::from(selector), OsString::from(&id)]);
                expected = Some(id);
            }
            ManagedHarness::Qwen => {
                // Qwen Code takes a caller-chosen id on `--session-id` for a
                // fresh session (an id that already exists is an error) and
                // appends to an existing one with `--resume <id>` (verified on
                // 0.29.6).
                let id = linked_session_id
                    .map(str::to_owned)
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let selector = if linked_session_id.is_some() {
                    "--resume"
                } else {
                    "--session-id"
                };
                args.extend([OsString::from(selector), OsString::from(&id)]);
                expected = Some(id);
            }
            ManagedHarness::Junie => {
                // Junie CLI generates its own session id (`session-YYMMDD-HHMMSS-xxxx`)
                // for a fresh session, so only a linked resume injects a
                // selector (`--session-id <id> --resume`).
                if let Some(id) = linked_session_id {
                    args.extend([
                        OsString::from("--session-id"),
                        OsString::from(id),
                        OsString::from("--resume"),
                    ]);
                    expected = Some(id.to_string());
                }
            }
        }
    }

    Ok(LaunchPlan {
        program,
        args,
        expected_session_id: expected,
        session_dir,
        mode,
    })
}

/// Apply the wrapper-owned dangerous-mode flag using native harness syntax.
/// Harnesses that already execute tools without a permission gate need no
/// extra argument. For Claude it also forces `bypassPermissions` through
/// `--settings` (see `CLAUDE_BYPASS_SETTINGS`). Idempotent.
pub fn apply_yolo(harness: ManagedHarness, args: &mut Vec<OsString>) {
    let flag = match harness {
        ManagedHarness::Claude => Some("--dangerously-skip-permissions"),
        ManagedHarness::Codex => Some("--dangerously-bypass-approvals-and-sandbox"),
        ManagedHarness::OpenCode | ManagedHarness::OpenCode2 => Some("--auto"),
        ManagedHarness::Pi => Some("--approve"),
        ManagedHarness::Crush => Some("--yolo"),
        ManagedHarness::Omp => None,
        ManagedHarness::Kimi => Some("--yolo"),
        ManagedHarness::CommandCode => Some("--yolo"),
        ManagedHarness::Kiro | ManagedHarness::KiroV3 => return apply_kiro_yolo(harness, args),
        ManagedHarness::Grok => Some("--yolo"),
        ManagedHarness::Antigravity => Some("--dangerously-skip-permissions"),
        ManagedHarness::Copilot => Some("--yolo"),
        ManagedHarness::Gemini => Some("--yolo"),
        ManagedHarness::Qwen => Some("--yolo"),
        ManagedHarness::Junie => Some("--brave"),
    };
    if let Some(flag) = flag {
        // Kimi's `--yolo` has hidden aliases (`--yes`, `--auto-approve`) and
        // conflicts with the distinct `--auto` mode, so any of those native
        // spellings already satisfies the wrapper's dangerous-mode request.
        // Grok's `--yolo` is a hidden alias of the documented
        // `--always-approve`; either spelling satisfies the request.
        let present: &[&str] = match harness {
            ManagedHarness::Kimi => &["--yolo", "-y", "--yes", "--auto-approve", "--auto"],
            ManagedHarness::CommandCode => &["--yolo", "--dangerously-skip-permissions"],
            ManagedHarness::Grok => &["--yolo", "--always-approve"],
            // Copilot documents `--allow-all` as the same permission set.
            ManagedHarness::Copilot => &["--yolo", "--allow-all"],
            // Gemini documents `-y` as the short alias of `--yolo` and
            // `--approval-mode` as the explicit approval-mode selector.
            ManagedHarness::Gemini => &["--yolo", "-y", "--approval-mode"],
            // Qwen Code has the same `-y` alias and `--approval-mode`
            // selector; an explicit narrower mode is never widened.
            ManagedHarness::Qwen => &["--yolo", "-y", "--approval-mode"],
            _ => &[flag],
        };
        if !has_flag(args, present) {
            args.push(OsString::from(flag));
        }
    }
    if harness == ManagedHarness::Claude && !has_claude_bypass_settings(args) {
        args.push(OsString::from("--settings"));
        args.push(OsString::from(CLAUDE_BYPASS_SETTINGS));
    }
}

/// Kiro's `--yolo`: `--trust-all-tools`, which kiro-cli accepts only as a
/// `chat` option. The root command rejects it, and a bare `kiro-cli` is
/// `kiro-cli chat`, whose options include every global one, so a launch
/// without `chat` gets both words up front. The v2 and v3 engines both honor
/// it, and v3 still applies its `permissions.yaml` denies. Other subcommands
/// (`mcp`, `login`) take no trust flag, and neither does a help or version
/// request, which starts no session: `chat` rejects the root's `--version`
/// and `--help-all`. A narrower native trust set is an explicit user choice
/// and is never widened. Checked against kiro-cli 3.1.0:
/// <https://kiro.dev/docs/reference/cli-commands/>,
/// <https://kiro.dev/docs/cli/v3/>.
fn apply_kiro_yolo(harness: ManagedHarness, args: &mut Vec<OsString>) {
    if kiro_yolo_engine_is_unverified(harness, args)
        || has_flag(args, &["--trust-all-tools", "-a", "--trust-tools"])
        || has_flag(args, KIRO_INFO_FLAGS)
    {
        return;
    }
    let trust = OsString::from("--trust-all-tools");
    match kiro_root_positional(args) {
        Some(index) if args[index] == OsStr::new("chat") => args.insert(index + 1, trust),
        Some(_) => {}
        None => {
            let mut chat = vec![OsString::from("chat"), trust];
            chat.append(args);
            *args = chat;
        }
    }
}

/// Whether `--yolo` has no verified Kiro flag for this launch: an
/// `--agent-engine` other than v2 or v3, which no adapter models. kiro-cli
/// accepts it next to `--v3`, which selects the v3 harness (and is what the
/// v3 plan prepends), so the engine value decides, not `--v3`.
#[must_use]
pub fn kiro_yolo_engine_is_unverified(harness: ManagedHarness, args: &[OsString]) -> bool {
    matches!(harness, ManagedHarness::Kiro | ManagedHarness::KiroV3)
        && has_flag(args, &["--agent-engine"])
        && !matches!(
            flag_value(args, &["--agent-engine"]).as_deref(),
            Some("v2" | "v3")
        )
}

/// The `--settings` value Claude's `--yolo` adds on top of
/// `--dangerously-skip-permissions`. `--skip` alone loses to a `defaultMode`
/// in the user's or project's settings.json; a `--settings` flag outranks
/// both, so this forces `bypassPermissions` over it. Claude Code still
/// enforces explicit `ask` and `deny` rules and its own command-safety checks
/// in every permission mode (documented: "Actions no mode auto-approves"), and
/// `--settings` permission arrays union with the other scopes rather than
/// replacing them, so this cannot silence an `ask` rule; the user removes
/// those. Through 3.4.2 this was the separate `--true-yolo`. See
/// `docs/design-yolo-safety-ai-jail.md` §4.
const CLAUDE_BYPASS_SETTINGS: &str = r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#;

fn has_claude_bypass_settings(args: &[OsString]) -> bool {
    args.windows(2).any(|pair| {
        pair[0] == OsStr::new("--settings") && pair[1] == OsStr::new(CLAUDE_BYPASS_SETTINGS)
    })
}

/// Give a managed OpenCode V2 launch a server of its own.
///
/// OpenCode V2 normally delegates to a shared per-user service. That service
/// keeps the environment of whichever launch started it, so its plugin would
/// report that launch's run id for every later session. Under ai-jail it can
/// also outlive the jailed client and create tool processes outside the jail's
/// PID namespace. A private `--standalone` server has this launch's
/// environment and ends with it
/// (<https://github.com/anomalyco/opencode/blob/dev/services/site/src/docs/content/network.mdx>).
/// An explicit `--server` remains authoritative:
/// it deliberately selects an external service and must not be silently
/// overridden.
///
/// Returns whether `--standalone` was added.
pub fn apply_opencode_private_server(harness: ManagedHarness, args: &mut Vec<OsString>) -> bool {
    if harness != ManagedHarness::OpenCode2
        || launch_mode(harness, args) != LaunchMode::Session
        || has_flag(args, &["--standalone", "--server"])
    {
        return false;
    }
    // After `--` the flag would be a positional argument.
    let end = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    args.insert(end, OsString::from("--standalone"));
    true
}

/// Where `--no-daemon` belongs in a managed Codex launch's final arguments, or
/// `None` when the launch must not get it.
///
/// Interactive Codex joins a shared app-server daemon, whose clients "use the
/// environment inherited when the daemon started"
/// (<https://github.com/openai/codex/blob/main/codex-rs/app-server-daemon/README.md>).
/// Its hooks would report the run that started it, not this one. `exec` never
/// uses the daemon, `agents` and `queue` are about the daemon's own sessions,
/// and an explicit `--remote` selects a server on purpose.
#[must_use]
pub fn codex_no_daemon_position(harness: ManagedHarness, args: &[OsString]) -> Option<usize> {
    if harness != ManagedHarness::Codex
        || launch_mode(harness, args) != LaunchMode::Session
        || codex_exec(args)
        || has_flag(args, &["--no-daemon", "--remote"])
    {
        return None;
    }
    let subcommand = first_arg_is(args, "resume") || first_arg_is(args, "fork");
    Some(usize::from(subcommand))
}

/// Whether a native invocation may use ai-memory's one-time adoption prompt.
/// Explicit selectors and utility/ephemeral invocations always pass through.
#[must_use]
pub fn allows_native_session_adoption(harness: ManagedHarness, native_args: &[OsString]) -> bool {
    launch_mode(harness, native_args) == LaunchMode::Session
        && !has_native_session_selector(harness, native_args)
        && !noninteractive_invocation(harness, native_args)
}

/// Whether a successful managed run represents an interactive session where
/// follow-up choices may be offered in the parent terminal.
///
/// Explicit native session selectors remain interactive; this differs from
/// [`allows_native_session_adoption`], which also rejects them because that
/// function controls a separate prompt for choosing an existing session.
#[must_use]
pub fn is_interactive_session_invocation(
    harness: ManagedHarness,
    native_args: &[OsString],
) -> bool {
    launch_mode(harness, native_args) == LaunchMode::Session
        && !noninteractive_invocation(harness, native_args)
}

fn noninteractive_invocation(harness: ManagedHarness, args: &[OsString]) -> bool {
    match harness {
        ManagedHarness::Claude => has_flag(args, &["--print", "-p"]),
        ManagedHarness::Codex => codex_exec(args),
        ManagedHarness::OpenCode | ManagedHarness::OpenCode2 => first_arg_is(args, "run"),
        ManagedHarness::Crush => first_arg_is(args, "run"),
        ManagedHarness::Pi | ManagedHarness::Omp => has_flag(args, &["--print", "-p"]),
        ManagedHarness::Kimi => has_flag(args, &["--prompt", "-p"]),
        ManagedHarness::CommandCode => has_flag(args, &["--print", "-p"]),
        ManagedHarness::Kiro | ManagedHarness::KiroV3 => has_flag(args, &["--no-interactive"]),
        ManagedHarness::Grok => {
            has_flag(args, &["--single", "-p", "--prompt-file", "--prompt-json"])
        }
        // `--prompt` is a documented alias of `--print`. `--prompt-interactive`
        // / `-i` is NOT: it seeds a prompt and then keeps the session open, so
        // it stays adoptable.
        ManagedHarness::Antigravity => has_flag(args, &["--print", "-p", "--prompt"]),
        // `-i`/`--interactive` seeds a prompt and keeps the session open.
        ManagedHarness::Copilot => has_flag(args, &["--prompt", "-p"]),
        // `-i`/`--prompt-interactive` seeds a prompt and keeps the session open.
        ManagedHarness::Gemini => has_flag(args, &["--prompt", "-p"]),
        // A positional query is one-shot unless `-i`/`--prompt-interactive`
        // keeps the session open (`qwen --help`, 0.29.6). Structured stdin
        // (`--input-format stream-json`) is a headless SDK channel.
        ManagedHarness::Qwen => {
            has_flag(args, &["--prompt", "-p"])
                || flag_value(args, &["--input-format"]).as_deref() == Some("stream-json")
                || qwen_root_positional(args).is_some()
                    && !has_flag(args, &["--prompt-interactive", "-i"])
        }
        // `--prompt` starts interactive mode with an initial prompt (adoptable);
        // `--task` or a positional task, `--output-format`, `--input-format`,
        // `--act-as-interactive`, `--review`, `--ship`, and `--demo` run
        // headless or as one-shot modes
        // (<https://junie.jetbrains.com/docs/parameters.html>).
        ManagedHarness::Junie => {
            has_flag(
                args,
                &[
                    "--task",
                    "--output-format",
                    "--input-format",
                    "--act-as-interactive",
                    "--review",
                    "--ship",
                    "--demo",
                ],
            ) || junie_root_positional(args).is_some()
        }
    }
}

/// Kiro's help and version flags. `-v` is verbose there (the version short
/// flag is `-V`).
const KIRO_INFO_FLAGS: &[&str] = &["--help", "-h", "--version", "-V", "--help-all"];

fn launch_mode(harness: ManagedHarness, args: &[OsString]) -> LaunchMode {
    // Kiro's `-v` is verbose, so the generic version-flag check must not send
    // `kiro-cli -v` through unmanaged.
    let version_flags: &[&str] = if matches!(harness, ManagedHarness::Kiro | ManagedHarness::KiroV3)
    {
        KIRO_INFO_FLAGS
    } else {
        &["--help", "-h", "--version", "-v"]
    };
    if has_flag(args, version_flags)
        || has_flag(args, &["--no-session", "--no-session-persistence"])
    {
        return LaunchMode::Passthrough;
    }
    if harness == ManagedHarness::CommandCode && has_flag(args, &["--list-models", "--ide-setup"]) {
        return LaunchMode::Passthrough;
    }
    if harness == ManagedHarness::Gemini
        && has_flag(
            args,
            &[
                "--list-sessions",
                "--delete-session",
                "--list-extensions",
                "-l",
            ],
        )
    {
        return LaunchMode::Passthrough;
    }
    if harness == ManagedHarness::Qwen && qwen_runs_outside_managed_session(args) {
        return LaunchMode::Passthrough;
    }
    // ACP mode belongs to the ACP client, and `--project`/`-p` runs Junie in
    // another directory, whose session is not this checkout's.
    if harness == ManagedHarness::Junie && has_flag(args, &["--acp", "--project", "-p"]) {
        return LaunchMode::Passthrough;
    }
    if matches!(harness, ManagedHarness::Kiro | ManagedHarness::KiroV3) {
        // An unknown non-v2 engine remains passthrough rather than being
        // assigned to either incompatible adapter. Headless runs and one-shot
        // list/delete flags are not session-bearing.
        if harness == ManagedHarness::Kiro && kiro_selects_non_default_engine(args)
            || has_flag(
                args,
                &[
                    "--no-interactive",
                    "--list-sessions",
                    "-l",
                    "--list-models",
                    "--delete-session",
                    "-d",
                ],
            )
        {
            return LaunchMode::Passthrough;
        }
    }
    if harness == ManagedHarness::Codex
        && codex_exec(args)
        && args
            .get(1)
            .and_then(|arg| arg.to_str())
            .is_some_and(|command| matches!(command, "review" | "help"))
    {
        return LaunchMode::Passthrough;
    }
    let utility = match harness {
        ManagedHarness::Claude => [
            "agents",
            "auth",
            "auto-mode",
            "doctor",
            "install",
            "mcp",
            "plugin",
            "plugins",
            "project",
            "setup-token",
            "ultrareview",
            "update",
            "upgrade",
        ]
        .as_slice(),
        // Root utilities in `codex --help` (0.179.0).
        // <https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/cli/src/main.rs#L145-L222>
        ManagedHarness::Codex => [
            "agents",
            "review",
            "login",
            "logout",
            "mcp",
            "plugin",
            "mcp-server",
            "app-server",
            "remote-control",
            "completion",
            "update",
            "doctor",
            "sandbox",
            "debug",
            "apply",
            "a",
            "queue",
            "archive",
            "delete",
            "migrate-rollouts",
            "migrate-nfs-db",
            "unarchive",
            "cloud",
            "cloud-tasks",
            "exec-server",
            "features",
            "help",
        ]
        .as_slice(),
        ManagedHarness::OpenCode => [
            "completion",
            "acp",
            "mcp",
            "attach",
            "debug",
            "providers",
            "agent",
            "upgrade",
            "uninstall",
            "serve",
            "web",
            "models",
            "stats",
            "export",
            "import",
            "github",
            "pr",
            "session",
            "plugin",
            "db",
        ]
        .as_slice(),
        // V2 subcommands, originally verified on the side-by-side
        // `opencode2 v0.0.0-beta-18999` binary and retained for the legacy
        // force-V2 spelling. `run` stays session-bearing (see
        // `noninteractive_invocation`); `mini` is the minimal interactive UI.
        ManagedHarness::OpenCode2 => [
            "upgrade", "acp", "api", "debug", "console", "auth", "mcp", "plugin", "models",
            "stats", "export", "import", "service", "pair", "serve",
        ]
        .as_slice(),
        ManagedHarness::Pi => {
            ["install", "remove", "uninstall", "update", "list", "config"].as_slice()
        }
        ManagedHarness::Crush => [
            "completion",
            "dirs",
            "help",
            "login",
            "logout",
            "logs",
            "models",
            "projects",
            "server",
            "session",
            "stats",
            "update-providers",
        ]
        .as_slice(),
        ManagedHarness::Omp => [
            "acp",
            "agents",
            "auth-broker",
            "auth-gateway",
            "commit",
            "config",
            "grep",
            "grievances",
            "plugin",
            "read",
            "search",
            "setup",
            "shell",
            "ssh",
            "stats",
            "update",
            "worktree",
        ]
        .as_slice(),
        ManagedHarness::Kimi => [
            "export",
            "provider",
            "acp",
            "web",
            "server",
            "login",
            "doctor",
            "vis",
            "migrate",
            // `update` is an alias of `upgrade`; both must pass through.
            "upgrade",
            "update",
            "__plugin_run_node",
        ]
        .as_slice(),
        ManagedHarness::CommandCode => [
            "info",
            "status",
            "help",
            "whoami",
            "update",
            "feedback",
            "taste",
            "learn-taste",
            "mcp",
            "skills",
            "mods",
            "login",
            "logout",
        ]
        .as_slice(),
        // Every root command except `chat` in kiro-cli 2.16.2. Bare and
        // flags-only invocations open chat and remain session-bearing.
        ManagedHarness::Kiro | ManagedHarness::KiroV3 => [
            "debug",
            "settings",
            "setup",
            "update",
            "diagnostic",
            "init",
            "theme",
            "issue",
            "login",
            "logout",
            "whoami",
            "profile",
            "user",
            "doctor",
            "launch",
            "quit",
            "restart",
            "integrations",
            "translate",
            "dashboard",
            "mcp",
            "inline",
            "agent",
            "acp",
            "help",
        ]
        .as_slice(),
        // `agent` covers the stdio/headless/serve/leader runners, which manage
        // their own session lifecycles and must not receive selectors.
        ManagedHarness::Grok => [
            "agent",
            "completions",
            "dashboard",
            "doctor",
            "export",
            "help",
            "inspect",
            "leader",
            "login",
            "logout",
            "mcp",
            "memory",
            "models",
            "plugin",
            "sessions",
            "setup",
            "trace",
            "update",
            "version",
            "v",
            "worktree",
            "wrap",
        ]
        .as_slice(),
        // Every root utility command in Antigravity CLI 1.5.28 (`agy --help`).
        ManagedHarness::Antigravity => [
            "acp",
            "agent",
            "agents",
            "changelog",
            "conversations",
            "help",
            "install",
            "login",
            "logout",
            "mcp",
            "mic-serve",
            "models",
            "plugin",
            "plugins",
            "remote-control",
            "update",
            "usage",
        ]
        .as_slice(),
        // Every root command in Copilot CLI 1.0.92 (`copilot --help`).
        ManagedHarness::Copilot => [
            "app",
            "completion",
            "config",
            "help",
            "init",
            "instruction",
            "login",
            "lsp",
            "mcp",
            "memories",
            "plugin",
            "sandbox",
            "sessions",
            "skill",
            "update",
            "version",
            "workflow",
        ]
        .as_slice(),
        // Every root command in Gemini CLI 0.64.0 (`gemini --help`), including
        // singular aliases (`extension`, `skill`, `hook`).
        ManagedHarness::Gemini => [
            "mcp",
            "extensions",
            "extension",
            "skills",
            "skill",
            "hooks",
            "hook",
            "gemma",
        ]
        .as_slice(),
        // Every root command in Qwen Code 0.29.6 (`qwen --help`).
        ManagedHarness::Qwen => QWEN_ROOT_COMMANDS,
        // Root utility subcommands in Junie CLI 26.12 (`junie --help`).
        ManagedHarness::Junie => [
            "update",
            "list-models",
            "cache",
            "teleport-session",
            "continue-session",
        ]
        .as_slice(),
    };
    let first = match harness {
        ManagedHarness::Kiro | ManagedHarness::KiroV3 => kiro_root_subcommand(args),
        ManagedHarness::Gemini => gemini_root_subcommand(args),
        ManagedHarness::Qwen => qwen_root_positional(args),
        _ => args.first().and_then(|arg| arg.to_str()),
    };
    if first.is_some_and(|value| utility.contains(&value)) {
        LaunchMode::Passthrough
    } else {
        LaunchMode::Session
    }
}

/// Whether the caller supplied a native resume, continue, fork, or session
/// selector. Wrapper recovery must not override an explicit native choice.
#[must_use]
pub fn has_native_session_selector(harness: ManagedHarness, args: &[OsString]) -> bool {
    match harness {
        ManagedHarness::Claude => has_flag(
            args,
            &["--resume", "-r", "--continue", "-c", "--session-id"],
        ),
        ManagedHarness::Codex => {
            // Both commands also work under `exec`. A fork names its parent,
            // so only `resume` supplies an id to `explicit_session_id`.
            // <https://developers.openai.com/codex/cli/reference/#codex-exec>
            args.get(usize::from(codex_exec(args)))
                .is_some_and(|arg| arg == "resume" || arg == "fork")
        }
        ManagedHarness::OpenCode | ManagedHarness::OpenCode2 => {
            has_flag(args, &["--session", "-s", "--continue", "-c", "--fork"])
        }
        ManagedHarness::Pi => has_flag(
            args,
            &[
                "--session",
                "--session-id",
                "--continue",
                "-c",
                "--resume",
                "-r",
                "--fork",
            ],
        ),
        ManagedHarness::Crush => has_flag(args, &["--session", "-s", "--continue", "-C"]),
        ManagedHarness::Omp => has_flag(args, &["--resume", "-r", "--continue", "-c"]),
        // `--resume`/`-r` is a hidden alias of `--session`; `-C` is a hidden
        // alias of `--continue`. A bare `--session` opens the native picker,
        // which still counts as an explicit user choice.
        ManagedHarness::Kimi => has_flag(
            args,
            &[
                "--session",
                "-S",
                "--resume",
                "-r",
                "--continue",
                "-c",
                "-C",
            ],
        ),
        ManagedHarness::CommandCode => has_flag(
            args,
            &[
                "--session",
                "--resume",
                "--sessions",
                "-r",
                "--continue",
                "-c",
                "--fork-session",
            ],
        ),
        ManagedHarness::Kiro | ManagedHarness::KiroV3 => has_flag(
            args,
            &["--resume", "-r", "--resume-id", "--resume-picker", "--list"],
        ),
        // A bare `--resume` opens Grok's native session picker; that is still
        // an explicit user choice. `--fork-session` modifies how the explicit
        // resume/continue selector behaves and never appears alone.
        ManagedHarness::Grok => has_flag(
            args,
            &[
                "--resume",
                "-r",
                "--continue",
                "-c",
                "--session-id",
                "-s",
                "--fork-session",
            ],
        ),
        // `--resume` / `-r` are aliases for `--conversation` (Antigravity CLI
        // 1.5.16+); `--continue` / `-c` resumes the most recent conversation
        // without naming one. All are explicit user choices, so nothing may be
        // injected over them.
        ManagedHarness::Antigravity => has_flag(
            args,
            &["--conversation", "--resume", "-r", "--continue", "-c"],
        ),
        // A bare `--resume` opens Copilot's session picker and `--connect`
        // attaches to a remote session; both are explicit user choices.
        ManagedHarness::Copilot => has_flag(
            args,
            &["--resume", "-r", "--continue", "--session-id", "--connect"],
        ),
        // `--resume`/`-r`, `--session-id`, and `--session-file` are mutually
        // exclusive explicit session selectors in Gemini CLI.
        ManagedHarness::Gemini => {
            has_flag(args, &["--resume", "-r", "--session-id", "--session-file"])
        }
        // A bare `--resume` opens Qwen Code's session picker and `--continue`
        // resumes the newest session of the project; `--fork-session` only
        // modifies one of those. All are explicit user choices.
        ManagedHarness::Qwen => has_flag(
            args,
            &[
                "--resume",
                "-r",
                "--continue",
                "-c",
                "--session-id",
                "--fork-session",
            ],
        ),
        // Junie CLI uses `--session-id`, `--resume`, and `--fork-session`, and
        // takes a `junie://sessions/<id>` link as the positional argument
        // (<https://junie.jetbrains.com/docs/parameters.html>).
        ManagedHarness::Junie => {
            has_flag(args, &["--session-id", "--resume", "--fork-session"])
                || junie_session_link(args).is_some()
        }
    }
}

/// Scheme Junie CLI session links use (`junie://sessions/<id>`).
const JUNIE_SESSION_LINK_PREFIX: &str = "junie://sessions/";

/// The session id of a `junie://sessions/<id>` link passed as Junie's
/// positional argument.
fn junie_session_link(args: &[OsString]) -> Option<String> {
    args.iter()
        .filter_map(|arg| arg.to_str())
        .find_map(|arg| arg.strip_prefix(JUNIE_SESSION_LINK_PREFIX))
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned)
}

fn explicit_session_id(harness: ManagedHarness, args: &[OsString]) -> Option<String> {
    match harness {
        // `--fork-session` writes a new session, so the resumed id is not the
        // one the run produces; only a `--session-id` names the fork (Claude
        // Code changelog: "custom session IDs when forking sessions with
        // `--session-id` combined with `--resume` or `--continue` and
        // `--fork-session`").
        // <https://code.claude.com/docs/en/cli-reference>
        ManagedHarness::Claude if has_flag(args, &["--fork-session"]) => {
            flag_value(args, &["--session-id"])
        }
        ManagedHarness::Claude => flag_value(args, &["--resume", "-r", "--session-id"]),
        ManagedHarness::Codex => {
            if codex_exec(args) && args.get(1).and_then(|arg| arg.to_str()) == Some("resume") {
                args.get(2)
                    .and_then(|value| value.to_str())
                    .filter(|value| !value.starts_with('-'))
                    .map(str::to_owned)
            } else {
                positional_after_command(args, &["resume"])
            }
        }
        ManagedHarness::OpenCode | ManagedHarness::OpenCode2 => {
            if has_flag(args, &["--fork"]) {
                None
            } else {
                flag_value(args, &["--session", "-s"])
            }
        }
        ManagedHarness::Pi => flag_value(args, &["--session", "--session-id"]),
        ManagedHarness::Crush => flag_value(args, &["--session", "-s"]),
        ManagedHarness::Omp => flag_value(args, &["--resume", "-r"]),
        // A bare `--session`/`--resume` opens the picker: `flag_value`
        // returns `None` when no value follows, as intended.
        ManagedHarness::Kimi => flag_value(args, &["--session", "-S", "--resume", "-r"]),
        ManagedHarness::CommandCode if has_flag(args, &["--fork-session"]) => None,
        ManagedHarness::CommandCode => flag_value(args, &["--session", "--resume", "-r"]),
        ManagedHarness::Kiro | ManagedHarness::KiroV3 => flag_value(args, &["--resume-id"]),
        // Grok's fork takes its new id from `-s`/`--session-id`, which with
        // `-r`/`-c` is only accepted together with `--fork-session`.
        // <https://docs.grok.com/build/cli/reference>,
        // <https://github.com/xai-org/grok-build/blob/main/crates/codegen/xai-grok-pager/docs/user-guide/14-headless-mode.md>
        ManagedHarness::Grok if has_flag(args, &["--fork-session"]) => {
            flag_value(args, &["--session-id", "-s"])
        }
        ManagedHarness::Grok => flag_value(args, &["--resume", "-r", "--session-id", "-s"]),
        // A bare `--continue` names no conversation in `build_launch_plan`:
        // `run` resolves it against the checkout's conversation store when a
        // local top-level conversation exists, or leaves `--continue` intact
        // when none does.
        ManagedHarness::Antigravity => flag_value(args, &["--conversation", "--resume", "-r"]),
        ManagedHarness::Copilot => flag_value(args, &["--resume", "-r", "--session-id"]),
        ManagedHarness::Gemini => flag_value(args, &["--resume", "-r", "--session-id"]),
        // `--fork-session` writes a new session, so the resumed id is not
        // the one the run produces.
        ManagedHarness::Qwen => {
            if has_flag(args, &["--fork-session"]) {
                None
            } else {
                flag_value(args, &["--resume", "-r", "--session-id"])
            }
        }
        // `--fork-session` copies the session into a new one, so the selected
        // id is not the one the run produces.
        ManagedHarness::Junie => {
            if has_flag(args, &["--fork-session"]) {
                None
            } else {
                flag_value(args, &["--session-id"])
                    .map(|value| {
                        value
                            .strip_prefix(JUNIE_SESSION_LINK_PREFIX)
                            .unwrap_or(&value)
                            .to_owned()
                    })
                    .or_else(|| junie_session_link(args))
            }
        }
    }
}

/// Flags in Antigravity CLI 1.5.28 (`agy --help`) that consume the next
/// argument when not written in `--flag=value` form. Skipping their values
/// keeps a prompt such as `-i --continue` from being treated as the
/// `--continue` selector.
const ANTIGRAVITY_VALUE_FLAGS: &[&str] = &[
    "--add-dir",
    "--agent",
    "--conversation",
    "--effort",
    "-i",
    "--input-format",
    "--json-schema",
    "--log-file",
    "--mode",
    "--model",
    "--output-format",
    "-p",
    "--print",
    "--print-timeout",
    "--project",
    "--prompt",
    "--prompt-interactive",
    "-r",
    "--resume",
    "--settings",
];

fn antigravity_bool_flag(arg: &str, names: &[&str]) -> Option<bool> {
    for name in names {
        if arg == *name {
            return Some(true);
        }
        if let Some(raw) = arg.strip_prefix(&format!("{name}=")) {
            return match raw {
                "1" | "t" | "T" | "true" | "TRUE" | "True" => Some(true),
                "0" | "f" | "F" | "false" | "FALSE" | "False" => Some(false),
                _ => None,
            };
        }
    }
    None
}

fn antigravity_continue_flag_indices(args: &[OsString]) -> Option<Vec<usize>> {
    let mut indices = Vec::new();
    let mut continue_enabled = false;
    let mut remote_agent = false;
    let mut new_project = false;
    let mut index = 0usize;
    while index < args.len() {
        let Some(text) = args[index].to_str() else {
            index += 1;
            continue;
        };
        if text == "--" {
            break;
        }
        if ["--conversation", "--resume", "-r"]
            .iter()
            .any(|name| text == *name || text.starts_with(&format!("{name}=")))
        {
            return None;
        }
        if let Some(value) = antigravity_bool_flag(text, &["--remote-agent"]) {
            remote_agent = value;
            index += 1;
            continue;
        }
        if let Some(value) = antigravity_bool_flag(text, &["--new-project"]) {
            new_project = value;
            index += 1;
            continue;
        }
        if ANTIGRAVITY_VALUE_FLAGS.contains(&text) {
            index += 2;
            continue;
        }
        if let Some(value) = antigravity_bool_flag(text, &["--continue", "-c"]) {
            indices.push(index);
            continue_enabled = value;
        }
        index += 1;
    }
    (!remote_agent && !new_project && continue_enabled && !indices.is_empty()).then_some(indices)
}

/// Whether an Antigravity session invocation passed `--continue` / `-c`
/// without an explicit `--conversation` / `--resume` / `-r` ID, `--remote-agent`,
/// or `--new-project`.
///
/// `ai-memory run` canonicalizes the checkout working directory, while `agy
/// --continue` matches recorded workspace `file://` URIs literally without
/// resolving symlinks. Resolving `--continue` against the checkout's local
/// conversation store lets `agy` resume a conversation opened through a
/// symlinked path spelling (for example `~/Projects/repo` vs
/// `/mnt/data/Projects/repo`).
#[must_use]
pub fn antigravity_requests_continue(harness: ManagedHarness, args: &[OsString]) -> bool {
    harness == ManagedHarness::Antigravity
        && launch_mode(harness, args) == LaunchMode::Session
        && antigravity_continue_flag_indices(args).is_some()
}

/// Replace Antigravity's bare `--continue` / `-c` flag in `plan` with
/// `--conversation <session_id>` and record `expected_session_id`.
///
/// Returns `Ok(false)` without touching `plan` when `plan.args` does not
/// carry an eligible `--continue` / `-c` request.
pub fn rewrite_antigravity_continue(plan: &mut LaunchPlan, session_id: &str) -> Result<bool> {
    ai_memory_core::NativeSessionIdentity::parse(
        session_id,
        &ai_memory_core::Sanitizer::builtin(),
    )?;
    if plan.mode != LaunchMode::Session {
        return Ok(false);
    }
    let Some(indices) = antigravity_continue_flag_indices(&plan.args) else {
        return Ok(false);
    };
    let last = *indices.last().unwrap_or(&0);
    let mut rebuilt = Vec::with_capacity(plan.args.len() + 1);
    for (index, arg) in plan.args.iter().enumerate() {
        if index == last {
            rebuilt.push(OsString::from("--conversation"));
            rebuilt.push(OsString::from(session_id));
        } else if !indices.contains(&index) {
            rebuilt.push(arg.clone());
        }
    }
    plan.args = rebuilt;
    plan.expected_session_id = Some(session_id.to_owned());
    Ok(true)
}

fn first_arg_is(args: &[OsString], expected: &str) -> bool {
    args.first().and_then(|value| value.to_str()) == Some(expected)
}

/// `codex exec`, or `codex e`: Codex's CLI aliases `exec` as `e` (and `apply`
/// as `a`, `cloud` as `cloud-tasks`), so both spellings run the same command.
fn codex_exec(args: &[OsString]) -> bool {
    first_arg_is(args, "exec") || first_arg_is(args, "e")
}

fn kiro_root_subcommand(args: &[OsString]) -> Option<&str> {
    args.get(kiro_root_positional(args)?)?.to_str()
}

/// Index of the first root positional (the subcommand), skipping global flags
/// and the values of the ones that take a value. An argument that is not UTF-8
/// counts as the positional, so nothing is placed before or after it.
fn kiro_root_positional(args: &[OsString]) -> Option<usize> {
    let mut index = 0;
    while index < args.len() {
        let Some(value) = args[index].to_str() else {
            return Some(index);
        };
        if matches!(value, "--agent" | "--resume-id" | "--repo") {
            index += 2;
            continue;
        }
        if ["--agent=", "--resume-id=", "--repo="]
            .iter()
            .any(|prefix| value.starts_with(prefix))
        {
            index += 1;
            continue;
        }
        if value.starts_with('-') {
            index += 1;
            continue;
        }
        return Some(index);
    }
    None
}

/// Every root command of Qwen Code 0.29.6 (`qwen --help`). None starts a
/// managed conversation, so all pass through.
const QWEN_ROOT_COMMANDS: &[&str] = &[
    "agents",
    "attach",
    "autofix-pr",
    "auth",
    "batch",
    "board",
    "channel",
    "daemon",
    "extensions",
    "hooks",
    "mcp",
    "memory",
    "review",
    "sandbox",
    "serve",
    "sessions",
    "update",
];

/// Qwen Code root options that take one value (`qwen --help`, 0.29.6).
/// `--resume` and `--worktree` take an optional one, which yargs still binds
/// to a following non-option argument.
const QWEN_VALUE_OPTIONS: &[&str] = &[
    "--telemetry-target",
    "--telemetry-otlp-endpoint",
    "--telemetry-otlp-protocol",
    "--telemetry-outfile",
    "--proxy",
    "--model",
    "-m",
    "--advisor",
    "--workflow-mode",
    "--prompt",
    "-p",
    "--prompt-interactive",
    "-i",
    "--system-prompt",
    "--append-system-prompt",
    "--output-style",
    "--sandbox",
    "-s",
    "--sandbox-image",
    "--approval-mode",
    "--channel",
    "--mcp-config",
    "--openai-logging-dir",
    "--openai-api-key",
    "--openai-base-url",
    "--input-format",
    "--output-format",
    "-o",
    "--json-fd",
    "--json-file",
    "--json-schema",
    "--input-file",
    "--resume",
    "-r",
    "--session-id",
    "--worktree",
    "--max-session-turns",
    "--max-wall-time",
    "--max-tool-calls",
    "--max-subagent-depth",
    "--auth-type",
];

/// Qwen Code array options: yargs binds every following non-option argument.
const QWEN_ARRAY_OPTIONS: &[&str] = &[
    "--fallback-model",
    "--allowed-mcp-server-names",
    "--disable-mcp-server",
    "--allowed-tools",
    "--extensions",
    "-e",
    "--include-directories",
    "--add-dir",
    "--core-tools",
    "--exclude-tools",
    "--disabled-slash-commands",
];

/// The first root positional of a Qwen Code invocation: a utility command or
/// the one-shot query. Option values are skipped the way yargs binds them, and
/// a boolean option may carry an explicit `true`/`false`. An argument that is
/// not UTF-8 counts as the positional.
fn qwen_root_positional(args: &[OsString]) -> Option<&str> {
    let mut index = 0;
    while index < args.len() {
        let Some(text) = args[index].to_str() else {
            return Some("");
        };
        index += 1;
        if text == "--" {
            return args.get(index).map(|arg| arg.to_str().unwrap_or(""));
        }
        if !text.starts_with('-') || text == "-" {
            return Some(text);
        }
        if text.contains('=') {
            continue;
        }
        let next_is_value = |index: usize| {
            args.get(index)
                .and_then(|arg| arg.to_str())
                .is_some_and(|value| !value.starts_with('-'))
        };
        if QWEN_VALUE_OPTIONS.contains(&text) {
            if next_is_value(index) {
                index += 1;
            }
        } else if QWEN_ARRAY_OPTIONS.contains(&text) {
            while next_is_value(index) {
                index += 1;
            }
        } else if args
            .get(index)
            .is_some_and(|value| value == "true" || value == "false")
        {
            index += 1;
        }
    }
    None
}

/// Junie CLI options that take a value (`junie --help`, 26.12; the CLI
/// reference at <https://junie.jetbrains.com/docs/parameters.html>). Boolean
/// options may take an explicit `true`/`false`.
const JUNIE_VALUE_OPTIONS: &[&str] = &[
    "-a",
    "--auth",
    "--service-account-id",
    "--service-account-secret",
    "--workspace-id",
    "--anthropic-api-key",
    "--google-api-key",
    "--grok-api-key",
    "--meta-api-key",
    "--openai-api-key",
    "--openrouter-api-key",
    "--litellm-url",
    "--litellm-api-key",
    "--input-format",
    "--output-format",
    "--json-output-file",
    "--guidelines-filename",
    "--ide-guidelines",
    "--model",
    "--project",
    "-p",
    "--session-id",
    "--prompt",
    "--system-prompt",
    "--task",
    "--effort",
    "--provider",
    "--max-steps",
    "--allowed-tools",
    "-c",
    "--cache-dir",
    "--config-location",
    "--mcp-location",
    "--model-location",
    "--skill-location",
    "--command-location",
    "--agent",
    "--agent-location",
    "--extensions-default-location",
    "--max-rounds",
];

/// The first positional argument of a Junie launch, which Junie runs as a
/// headless task. A `junie://sessions/<id>` link is a session selector, not a
/// task.
fn junie_root_positional(args: &[OsString]) -> Option<&str> {
    let mut index = 0;
    while index < args.len() {
        let Some(text) = args[index].to_str() else {
            return Some("");
        };
        index += 1;
        if text == "--" {
            return args.get(index).map(|arg| arg.to_str().unwrap_or(""));
        }
        if !text.starts_with('-') || text == "-" {
            if text.starts_with(JUNIE_SESSION_LINK_PREFIX) {
                continue;
            }
            return Some(text);
        }
        if text.contains('=') {
            continue;
        }
        let next = args.get(index).and_then(|arg| arg.to_str());
        if JUNIE_VALUE_OPTIONS.contains(&text) {
            if next.is_some_and(|value| !value.starts_with('-')) {
                index += 1;
            }
        } else if next.is_some_and(|value| value == "true" || value == "false") {
            index += 1;
        }
    }
    None
}

/// Qwen Code invocations that never produce a transcript of this checkout:
/// listing extensions, ACP mode (the ACP client owns the sessions), chat
/// recording turned off, and `--worktree`, whose session lives in another
/// checkout.
fn qwen_runs_outside_managed_session(args: &[OsString]) -> bool {
    has_flag(args, &["--list-extensions", "-l", "--acp", "--worktree"])
        || args.iter().any(|arg| arg == "--chat-recording=false")
        || args
            .windows(2)
            .any(|pair| pair[0] == "--chat-recording" && pair[1] == "false")
        || has_flag(args, &["--no-chat-recording"])
}

/// Gemini accepts its global debug option before a utility command. Leave
/// session-only options untouched so their values cannot be read as commands.
fn gemini_root_subcommand(mut args: &[OsString]) -> Option<&str> {
    while let Some((arg, rest)) = args.split_first() {
        let text = arg.to_str()?;
        args = match text {
            "--debug" | "-d" => {
                if rest
                    .first()
                    .is_some_and(|value| value == "true" || value == "false")
                {
                    &rest[1..]
                } else {
                    rest
                }
            }
            "--no-debug" | "--debug=true" | "--debug=false" | "-d=true" | "-d=false" => rest,
            _ => return Some(text),
        };
    }
    None
}

fn has_flag(args: &[OsString], names: &[&str]) -> bool {
    args.iter().any(|arg| {
        let Some(value) = arg.to_str() else {
            return false;
        };
        names
            .iter()
            .any(|name| value == *name || value.starts_with(&format!("{name}=")))
    })
}

fn flag_value(args: &[OsString], names: &[&str]) -> Option<String> {
    for (index, arg) in args.iter().enumerate() {
        // Skip an argument that is not UTF-8 rather than ending the scan, as
        // `has_flag` and `flag_path` do. OS arguments are arbitrary byte
        // strings on Linux and macOS, so one stray byte anywhere ahead of the
        // selector used to hide a selector the user passed explicitly.
        let Some(value) = arg.to_str() else {
            continue;
        };
        for name in names {
            if value == *name {
                return args
                    .get(index + 1)
                    .and_then(|next| next.to_str())
                    .filter(|next| !next.starts_with('-'))
                    .map(str::to_owned);
            }
            if let Some(found) = value.strip_prefix(&format!("{name}="))
                && !found.is_empty()
            {
                return Some(found.to_string());
            }
        }
    }
    None
}

fn flag_path(args: &[OsString], names: &[&str]) -> Option<PathBuf> {
    for (index, arg) in args.iter().enumerate() {
        if names.iter().any(|name| arg == *name) {
            return args.get(index + 1).map(PathBuf::from);
        }
        let Some(value) = arg.to_str() else {
            continue;
        };
        for name in names {
            if let Some(found) = value.strip_prefix(&format!("{name}="))
                && !found.is_empty()
            {
                return Some(PathBuf::from(found));
            }
        }
    }
    None
}

/// A harness home variable's directory, or `None` when it is unset or blank.
///
/// Blank (empty or whitespace-only) counts as unset on purpose: an
/// exported-but-empty variable is far more often an unset shell expansion than
/// a request to use the filesystem root or a directory named by whitespace.
/// Session import and the hook/MCP installers share this one rule, so a blank
/// override never sends one to the default home and the other to `<cwd>/ /`.
pub fn env_dir_override(value: Option<OsString>) -> Option<PathBuf> {
    let value = value?;
    if value.to_str().is_some_and(|text| text.trim().is_empty()) {
        return None;
    }
    Some(PathBuf::from(value))
}

/// The profile an OMP command line selects with a leading `--profile` (after
/// an optional `launch` or `acp`), which OMP ranks above `OMP_PROFILE`.
///
/// Only the leading position is read. OMP stops extracting global flags at a
/// subcommand (`omp grep --profile x` greps for `--profile`) and at `--`, and a
/// string flag such as `--system-prompt` takes a following `--profile` as its
/// value; telling those apart later in the line needs OMP's own flag tables.
/// A `--profile` anywhere else is left to the environment instead of guessed,
/// and so is a leading one that a later `--profile` might override.
pub fn omp_profile_flag(args: &[OsString]) -> Option<String> {
    let args: Vec<&str> = args.iter().map(|arg| arg.to_str()).collect::<Option<_>>()?;
    let mut rest = match args.first() {
        Some(&"launch" | &"acp") => &args[1..],
        _ => &args[..],
    };
    let mut profile = None;
    loop {
        match rest {
            [flag, value, tail @ ..] if *flag == "--profile" => {
                profile = Some(*value);
                rest = tail;
            }
            [flag, tail @ ..] if flag.starts_with("--profile=") => {
                profile = flag.strip_prefix("--profile=");
                rest = tail;
            }
            _ => break,
        }
    }
    let is_profile_flag = |arg: &&str| *arg == "--profile" || arg.starts_with("--profile=");
    if rest.iter().any(is_profile_flag) {
        return None;
    }
    profile
        .filter(|value| !value.is_empty() && !value.starts_with('-'))
        .map(str::to_owned)
}

/// The variables that relocate a harness's native store, the ones
/// [`build_launch_plan_with_env`] resolves its session directory from.
pub fn store_override_vars(harness: ManagedHarness) -> &'static [&'static str] {
    match harness {
        ManagedHarness::Claude => &["CLAUDE_CONFIG_DIR"],
        ManagedHarness::Codex => &["CODEX_HOME"],
        ManagedHarness::OpenCode | ManagedHarness::OpenCode2 => &["XDG_DATA_HOME"],
        ManagedHarness::Pi => &["PI_CODING_AGENT_SESSION_DIR", "PI_CODING_AGENT_DIR"],
        ManagedHarness::Omp => &[
            "PI_CODING_AGENT_SESSION_DIR",
            "PI_CODING_AGENT_DIR",
            "PI_CONFIG_DIR",
            "XDG_DATA_HOME",
        ],
        ManagedHarness::Kimi => &["KIMI_CODE_HOME"],
        ManagedHarness::Kiro | ManagedHarness::KiroV3 => &["KIRO_HOME"],
        ManagedHarness::Grok => &["GROK_HOME"],
        ManagedHarness::Copilot => &["COPILOT_HOME"],
        ManagedHarness::Gemini => &["GEMINI_CLI_HOME"],
        ManagedHarness::Qwen => &["QWEN_RUNTIME_DIR", "QWEN_HOME"],
        ManagedHarness::Junie => &["JUNIE_HOME"],
        ManagedHarness::Crush | ManagedHarness::CommandCode | ManagedHarness::Antigravity => &[],
    }
}

/// The `projects` folder Qwen Code writes a launch's sessions under, or `None`
/// for the default `~/.qwen/projects`. It follows `Storage.getRuntimeBaseDir()`
/// in Qwen Code 0.29.6: `QWEN_RUNTIME_DIR`, then `advanced.runtimeOutputDir`
/// from the merged settings, then `QWEN_HOME`
/// (<https://github.com/QwenLM/qwen-code/blob/v0.29.6/packages/core/src/config/storage.ts>).
/// Each value expands a leading `~` against `home` and resolves a relative
/// path against the launch `cwd`, as Qwen Code's `Storage.resolvePath` does.
/// `get` is the launch environment.
fn qwen_session_dir(
    cwd: &Path,
    home: &Path,
    get: impl Fn(&str) -> Option<OsString> + Copy,
) -> Option<PathBuf> {
    let resolve = |value: &str| qwen_resolve_path(value, cwd, home);
    let env_text =
        |name: &str| env_dir_override(get(name)).map(|value| value.to_string_lossy().into_owned());
    let base = env_text("QWEN_RUNTIME_DIR")
        .map(|value| resolve(&value))
        .or_else(|| {
            qwen_settings_runtime_output_dir(cwd, home, get)
                .map(|value| resolve(&qwen_expand_env(&value, get)))
        })
        .or_else(|| env_text("QWEN_HOME").map(|value| resolve(&value)))?;
    Some(base.join("projects"))
}

/// `advanced.runtimeOutputDir` from Qwen Code's settings layers, merged in its
/// order: system defaults, user, workspace, then system settings
/// (`readSettingsLayers` / `mergeSettings` in Qwen Code 0.29.6,
/// <https://github.com/QwenLM/qwen-code/blob/v0.29.6/packages/cli/src/config/settings.ts>).
/// The workspace layer counts only while folder trust is off, Qwen Code's
/// default; with it on, whether this checkout is trusted depends on rules
/// ai-memory does not model, so the workspace value is not used. An empty
/// value in the winning layer resets to the default, as `setRuntimeBaseDir`
/// does.
fn qwen_settings_runtime_output_dir(
    cwd: &Path,
    home: &Path,
    get: impl Fn(&str) -> Option<OsString> + Copy,
) -> Option<String> {
    let env_path = |name: &str| env_dir_override(get(name));
    let system = env_path("QWEN_CODE_SYSTEM_SETTINGS_PATH").unwrap_or_else(|| {
        PathBuf::from(if cfg!(target_os = "macos") {
            "/Library/Application Support/QwenCode/settings.json"
        } else if cfg!(windows) {
            "C:\\ProgramData\\qwen-code\\settings.json"
        } else {
            "/etc/qwen-code/settings.json"
        })
    });
    let system_defaults = env_path("QWEN_CODE_SYSTEM_DEFAULTS_PATH").unwrap_or_else(|| {
        system
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join("system-defaults.json")
    });
    let user = env_path("QWEN_HOME")
        .map(|dir| qwen_resolve_path(&dir.to_string_lossy(), cwd, home))
        .unwrap_or_else(|| home.join(".qwen"))
        .join("settings.json");
    let workspace = cwd.join(".qwen").join("settings.json");

    let read = |path: &Path| qwen_read_settings(path).unwrap_or(serde_json::Value::Null);
    let system = read(&system);
    let system_defaults = read(&system_defaults);
    let user_settings = read(&user);
    let folder_trust = [&system_defaults, &user_settings, &system]
        .into_iter()
        .rev()
        .find_map(|layer| {
            layer
                .pointer("/security/folderTrust/enabled")
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(false);
    // The workspace file of a launch from the home folder is the user file.
    let workspace = if folder_trust || same_existing_file(&workspace, &user) {
        serde_json::Value::Null
    } else {
        read(&workspace)
    };
    [&system_defaults, &user_settings, &workspace, &system]
        .into_iter()
        .rev()
        .find_map(|layer| {
            layer
                .pointer("/advanced/runtimeOutputDir")
                .and_then(serde_json::Value::as_str)
        })
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn same_existing_file(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// One Qwen Code settings file: JSON with `//` and `/* */` comments and an
/// optional byte-order mark, as its loader accepts through
/// `strip-json-comments`. A missing, oversized, or malformed file reads as
/// absent, as Qwen Code then ignores it too.
fn qwen_read_settings(path: &Path) -> Option<serde_json::Value> {
    const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SETTINGS_BYTES {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str(&strip_json_comments(raw))
        .ok()
        .filter(serde_json::Value::is_object)
}

/// Replace `//` line and `/* */` block comments outside string literals with
/// spaces, keeping line breaks.
// Hand-rolled rather than jsonc-parser: Qwen Code rejects trailing commas,
// which jsonc-parser would accept, and a file it ignores must read as absent.
fn strip_json_comments(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    while let Some(character) = chars.next() {
        if in_string {
            output.push(character);
            if character == '\\' {
                if let Some(escaped) = chars.next() {
                    output.push(escaped);
                }
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match (character, chars.peek()) {
            ('"', _) => {
                in_string = true;
                output.push(character);
            }
            ('/', Some('/')) => {
                for skipped in chars.by_ref() {
                    if skipped == '\n' {
                        output.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut previous = '\0';
                for skipped in chars.by_ref() {
                    if skipped == '\n' {
                        output.push('\n');
                    }
                    if previous == '*' && skipped == '/' {
                        break;
                    }
                    previous = skipped;
                }
                output.push(' ');
            }
            _ => output.push(character),
        }
    }
    output
}

/// Qwen Code expands `$NAME` and `${NAME}` in settings strings from the
/// environment and leaves an unset reference as written.
fn qwen_expand_env(value: &str, get: impl Fn(&str) -> Option<OsString>) -> String {
    let mut output = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('$') {
        output.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let (name, consumed) = if let Some(braced) = after.strip_prefix('{') {
            match braced.find('}') {
                Some(end) => (&braced[..end], end + 2),
                None => ("", 0),
            }
        } else {
            let end = after
                .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
                .unwrap_or(after.len());
            (&after[..end], end)
        };
        match get(name).filter(|_| !name.is_empty()) {
            Some(found) => output.push_str(&found.to_string_lossy()),
            None => output.push_str(&rest[start..start + 1 + consumed]),
        }
        rest = &rest[start + 1 + consumed..];
    }
    output.push_str(rest);
    output
}

/// Qwen Code's `Storage.resolvePath`: a leading `~` is the home folder and a
/// relative path is taken against `cwd`.
fn qwen_resolve_path(value: &str, cwd: &Path, home: &Path) -> PathBuf {
    let path = if value == "~" {
        home.to_path_buf()
    } else if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        rest.split(['/', '\\'])
            .filter(|segment| !segment.is_empty())
            .fold(home.to_path_buf(), |path, segment| path.join(segment))
    } else {
        PathBuf::from(value)
    };
    if path.is_absolute() {
        clean_path(&path)
    } else {
        clean_path(&cwd.join(path))
    }
}

/// OMP's active profile, resolved the way OMP resolves it
/// (`normalizeProfileName` and `resolveProfileEnv` in its
/// `pi-utils/src/dirs.ts`, checked against 18.2.5): an explicit `--profile`
/// wins, then `OMP_PROFILE` whenever it is set, even to an empty value, and
/// only then the legacy `PI_PROFILE`. The name is trimmed, and an empty,
/// whitespace-only or `default` name selects the default profile (`None`).
///
/// # Errors
/// Returns an error for a name OMP itself refuses, so ai-memory never wires a
/// profile directory OMP will not load.
fn omp_profile(
    explicit: Option<&str>,
    get: impl Fn(&str) -> Option<OsString>,
) -> Result<Option<String>> {
    let raw = match explicit {
        Some("") => bail!("--profile requires a profile name"),
        Some(name) => name.to_owned(),
        None => match get("OMP_PROFILE").or_else(|| get("PI_PROFILE")) {
            Some(value) => value
                .into_string()
                .map_err(|value| anyhow!("Invalid OMP profile {value:?}: not valid UTF-8"))?,
            None => return Ok(None),
        },
    };
    normalize_omp_profile(&raw)
}

/// OMP's `normalizeProfileName`: trimmed, with empty and `default` meaning the
/// default profile.
fn normalize_omp_profile(raw: &str) -> Result<Option<String>> {
    let name = raw.trim();
    if name.is_empty() || name == "default" {
        return Ok(None);
    }
    if !is_valid_omp_profile_name(name) {
        bail!(
            "Invalid OMP profile \"{raw}\". Profile names must match ^[a-z0-9][a-z0-9._-]{{0,63}}$, \
             cannot be \".\" or \"..\", cannot end with \".\", and cannot be a Windows reserved \
             device name (CON, PRN, AUX, NUL, COM0-9, LPT0-9, or any of those with an extension)."
        );
    }
    Ok(Some(name.to_owned()))
}

fn is_valid_omp_profile_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let lower_alnum = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let base = name.split('.').next().unwrap_or(name);
    let reserved = matches!(base, "con" | "prn" | "aux" | "nul")
        || (base.len() == 4
            && (base.starts_with("com") || base.starts_with("lpt"))
            && base.as_bytes()[3].is_ascii_digit());
    (1..=64).contains(&bytes.len())
        && lower_alnum(&bytes[0])
        && bytes[1..]
            .iter()
            .all(|byte| lower_alnum(byte) || matches!(byte, b'.' | b'_' | b'-'))
        && !name.ends_with('.')
        && !reserved
}

/// OMP's agent directory, where it loads extensions and `mcp.json` (and keeps
/// sessions unless XDG moves them, see [`omp_sessions_dir`]). A named profile
/// owns `<root>/profiles/<name>/agent` and ignores `PI_CODING_AGENT_DIR`; the
/// default profile honors a non-blank `PI_CODING_AGENT_DIR`, else
/// `<root>/agent`. `<root>` is `<home>/.omp`, renamed by `PI_CONFIG_DIR`.
///
/// # Errors
/// Returns the [`omp_profile`] error for a profile name OMP refuses.
pub fn omp_agent_dir(
    home: &Path,
    explicit_profile: Option<&str>,
    get: impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf> {
    Ok(match omp_profile(explicit_profile, &get)? {
        Some(profile) => omp_profile_agent_dir(home, &profile, &get),
        None => omp_default_agent_dir_override(home, &get)
            .unwrap_or_else(|| omp_config_root(home, &get).join("agent")),
    })
}

/// OMP's config root: `<home>/.omp`, or `<home>/<PI_CONFIG_DIR>` when that
/// variable renames it. OMP joins the value under the home with Node's
/// `path.join`, so an absolute value stays under the home and `..` walks up
/// from it, where `PathBuf::join` would replace the home instead.
fn omp_config_root(home: &Path, get: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    let name = env_dir_override(get("PI_CONFIG_DIR")).unwrap_or_else(|| PathBuf::from(".omp"));
    let mut root = home.to_path_buf();
    for component in name.components() {
        match component {
            Component::Normal(part) => root.push(part),
            Component::ParentDir => {
                root.pop();
            }
            // Node's `path.win32.join` keeps a drive or UNC prefix as plain
            // segments under the home (`C:\Users\me\server\share\omp`).
            // Appended as text: pushing `D:` would make it a new prefix.
            Component::Prefix(prefix) => {
                let text = prefix.as_os_str().to_string_lossy().into_owned();
                for part in text.split(['\\', '/']).filter(|part| !part.is_empty()) {
                    let path = root.as_mut_os_string();
                    if !path.to_string_lossy().ends_with(['\\', '/']) {
                        path.push(std::path::MAIN_SEPARATOR_STR);
                    }
                    path.push(part);
                }
            }
            Component::RootDir | Component::CurDir => {}
        }
    }
    root
}

/// `path` with `.` dropped and `..` folded lexically, without touching the
/// filesystem: Go's `filepath.Clean`, and the normalizing half of Node's
/// `path.resolve`. A `..` that would climb above the root is dropped.
pub fn clean_path(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match clean.components().next_back() {
                Some(Component::Normal(_)) => {
                    clean.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => clean.push(".."),
            },
            other => clean.push(other.as_os_str()),
        }
    }
    if clean.as_os_str().is_empty() {
        clean.push(".");
    }
    clean
}

/// Crush's global `crush.json`, resolved as Crush's `GlobalConfig()` does:
/// `$CRUSH_GLOBAL_CONFIG/crush.json`, else `$XDG_CONFIG_HOME/crush/crush.json`,
/// else `~/.config/crush/crush.json`. `get` is the launch environment, and a
/// blank value counts as unset, as for every other harness home; a managed
/// launch drops such a value from Crush too.
pub fn crush_global_config_path(home: &Path, get: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    let dir = |name| env_dir_override(get(name));
    if let Some(dir) = dir("CRUSH_GLOBAL_CONFIG") {
        return dir.join("crush.json");
    }
    dir("XDG_CONFIG_HOME")
        .unwrap_or_else(|| home.join(".config"))
        .join("crush")
        .join("crush.json")
}

/// The directory Crush keeps `crush.db` in when no `--data-dir` is given,
/// resolved as Crush's `setDefaults` does: the last `options.data_directory`
/// among its JSON configs, else the closest `.crush` from `cwd` up to the git
/// worktree root (not one directly in the home, and the walk stops at an
/// entry another user owns), else `<cwd>/.crush`. A relative value is taken
/// against `cwd`. `get` is the launch environment.
///
/// A `crushrc` can set the option as well, but reading it means running the
/// user's shell script, so a data directory set only there is not seen; pass
/// `--data-dir` to name it.
pub fn crush_data_dir(cwd: &Path, home: &Path, get: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    let cwd = clean_path(&std::path::absolute(cwd).unwrap_or_else(|_| cwd.to_path_buf()));
    let boundary = crate::repository::worktree_root(&cwd).unwrap_or_else(|| cwd.clone());
    // Crush gives up on both upward searches when it cannot stat the start.
    let walk = path_owner(&cwd)
        .ok()
        .map(|owner| (owner, crush_walk_up(&cwd, &boundary)));
    let configured = crush_config_files(&cwd, home, walk.as_ref(), &get)
        .iter()
        .fold(None, |value, file| {
            crush_config_data_directory(file).or(value)
        })
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    let dir = configured
        .or_else(|| {
            let (owner, dirs) = walk.as_ref()?;
            crush_closest_data_dir(dirs, *owner, home)
        })
        .unwrap_or_else(|| cwd.join(".crush"));
    // Crush's `SmartJoin`: a path that starts with a slash is absolute on
    // Windows too.
    let rooted = cfg!(windows) && dir.to_string_lossy().starts_with(['/', '\\']);
    if dir.is_absolute() || rooted {
        clean_path(&dir)
    } else {
        clean_path(&cwd.join(dir))
    }
}

/// [`crush_data_dir`] against ai-memory's own environment, for a store no
/// launch plan named (automatic session discovery).
pub(crate) fn crush_process_data_dir(cwd: &Path, home: &Path) -> PathBuf {
    crush_data_dir(cwd, home, |name| std::env::var_os(name))
}

/// Crush's JSON configs in merge order, later ones winning: the system file,
/// the global config, the global data config, then the project's
/// `crush.json` and `.crush.json` from the walk's top down to `cwd`.
fn crush_config_files(
    cwd: &Path,
    home: &Path,
    walk: Option<&(Option<u32>, Vec<PathBuf>)>,
    get: &impl Fn(&str) -> Option<OsString>,
) -> Vec<PathBuf> {
    // Crush tests these with `!= ""` and reads a relative path from its
    // working directory.
    let set = |name: &str| {
        get(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let global_data = if let Some(dir) = set("CRUSH_GLOBAL_DATA") {
        dir.join("crush.json")
    } else if let Some(dir) = set("XDG_DATA_HOME") {
        dir.join("crush").join("crush.json")
    } else if cfg!(windows) {
        set("LOCALAPPDATA")
            .unwrap_or_else(|| {
                PathBuf::from(get("USERPROFILE").unwrap_or_default())
                    .join("AppData")
                    .join("Local")
            })
            .join("crush")
            .join("crush.json")
    } else {
        home.join(".local")
            .join("share")
            .join("crush")
            .join("crush.json")
    };
    let mut files = Vec::new();
    if cfg!(not(windows)) {
        files.push(PathBuf::from("/etc/crush/crush.json"));
    }
    files.push(cwd.join(crush_global_config_path(home, get)));
    files.push(cwd.join(global_data));
    if let Some((owner, dirs)) = walk {
        for dir in dirs.iter().rev() {
            for name in ["crush.json", ".crush.json"] {
                let file = dir.join(name);
                if crush_probe(&file, *owner) == CrushProbe::Found {
                    files.push(file);
                }
            }
        }
    }
    files
}

/// `options.data_directory` from one JSON config, when it sets one.
fn crush_config_data_directory(file: &Path) -> Option<String> {
    let raw = std::fs::read(file).ok()?;
    let config = serde_json::from_slice::<serde_json::Value>(&raw).ok()?;
    config
        .get("options")?
        .get("data_directory")?
        .as_str()
        .map(str::to_owned)
}

/// Crush's `LookupClosestBounded(cwd, boundary, ".crush")` over `dirs`.
fn crush_closest_data_dir(dirs: &[PathBuf], owner: Option<u32>, home: &Path) -> Option<PathBuf> {
    for dir in dirs {
        let candidate = dir.join(".crush");
        match crush_probe(&candidate, owner) {
            CrushProbe::Missing => continue,
            CrushProbe::Refused => return None,
            CrushProbe::Found => return (dir != home).then_some(candidate),
        }
    }
    None
}

/// `cwd` and each parent up to `boundary`, compared with symlinks resolved,
/// or up to the filesystem root when `boundary` is not above `cwd` (Crush's
/// `traverseUpBounded`).
fn crush_walk_up(cwd: &Path, boundary: &Path) -> Vec<PathBuf> {
    let resolved = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| clean_path(path));
    let stop = resolved(boundary);
    let mut dirs = Vec::new();
    let mut dir = Some(cwd);
    while let Some(current) = dir {
        dirs.push(current.to_path_buf());
        if resolved(current) == stop {
            break;
        }
        dir = current.parent();
    }
    dirs
}

#[derive(Debug, PartialEq, Eq)]
enum CrushProbe {
    Found,
    Missing,
    Refused,
}

/// Crush's `probeEnt`: an entry owned by someone other than the walk's
/// owner, or one it cannot stat, is refused.
fn crush_probe(path: &Path, owner: Option<u32>) -> CrushProbe {
    match std::fs::metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => CrushProbe::Missing,
        Err(_) => CrushProbe::Refused,
        Ok(metadata) if owner.is_none_or(|owner| metadata_owner(&metadata) == Some(owner)) => {
            CrushProbe::Found
        }
        Ok(_) => CrushProbe::Refused,
    }
}

/// The uid Crush compares while walking up (`fsext.Owner`); `None` on
/// Windows, where Crush skips the check.
fn path_owner(path: &Path) -> std::io::Result<Option<u32>> {
    std::fs::metadata(path).map(|metadata| metadata_owner(&metadata))
}

#[cfg(unix)]
fn metadata_owner(metadata: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt as _;
    Some(metadata.uid())
}

#[cfg(not(unix))]
fn metadata_owner(_metadata: &std::fs::Metadata) -> Option<u32> {
    None
}

/// Where OMP keeps sessions when nothing names the session dir: its agent
/// dir's `sessions`, except that on Linux and macOS an agent dir at its
/// default location moves them under `$XDG_DATA_HOME/omp` (a named profile
/// under `$XDG_DATA_HOME/omp/profiles/<name>`) once that directory exists
/// (`DirResolver` in OMP's `dirs.ts`). Extensions and `mcp.json` never move.
fn omp_sessions_dir(
    home: &Path,
    explicit_profile: Option<&str>,
    get: impl Fn(&str) -> Option<OsString>,
    xdg_platform: bool,
    exists: impl Fn(&Path) -> bool,
) -> Result<PathBuf> {
    let profile = omp_profile(explicit_profile, &get)?;
    let agent_dir = omp_agent_dir(home, explicit_profile, &get)?;
    let default_location = match &profile {
        Some(name) => omp_profile_agent_dir(home, name, &get),
        None => omp_config_root(home, &get).join("agent"),
    };
    // OMP compares the override after `path.resolve`, so a relative or
    // `..`-laden spelling of the default location still counts as default.
    let resolved = std::path::absolute(&agent_dir)
        .map(|dir| clean_path(&dir))
        .unwrap_or_else(|_| agent_dir.clone());
    if xdg_platform
        && resolved == clean_path(&default_location)
        && let Some(data) = env_dir_override(get("XDG_DATA_HOME"))
    {
        let base = match &profile {
            Some(name) => data.join("omp").join("profiles").join(name),
            None => data.join("omp"),
        };
        if exists(&base) {
            return Ok(base.join("sessions"));
        }
    }
    Ok(agent_dir.join("sessions"))
}

/// The default profile's `PI_CODING_AGENT_DIR`, unless it is the agent dir a
/// parent OMP derived for its profile and exported to its children. OMP drops
/// such a value (`resolvePreProfileAgentDir` in `dirs.ts`), so a nested launch
/// back on the default profile uses `~/.omp/agent`, not the parent's profile.
fn omp_default_agent_dir_override(
    home: &Path,
    get: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    let dir = env_dir_override(get("PI_CODING_AGENT_DIR"))?;
    match inherited_omp_profile(&get) {
        Some(profile) if dir == omp_profile_agent_dir(home, &profile, &get) => None,
        _ => Some(dir),
    }
}

/// The profile the environment names for OMP (`OMP_PROFILE`, else
/// `PI_PROFILE`), or failing that `PI_PROFILE` on its own: the one OMP checks
/// an inherited `PI_CODING_AGENT_DIR` against. Invalid names count as none,
/// as in OMP's `readProfileFromEnvSafe`.
fn inherited_omp_profile(get: impl Fn(&str) -> Option<OsString>) -> Option<String> {
    let normalized =
        |value: Option<OsString>| normalize_omp_profile(value?.to_str()?).ok().flatten();
    normalized(get("OMP_PROFILE").or_else(|| get("PI_PROFILE")))
        .or_else(|| normalized(get("PI_PROFILE")))
}

/// The `OMP_PROFILE` / `PI_PROFILE` values under which ai-memory's resolvers
/// see what `omp --profile <profile>` sees in the environment `get` reads. A
/// named profile needs only `OMP_PROFILE`. `default` selects the default
/// profile but must keep the profile the environment named, which OMP still
/// uses to drop a `PI_CODING_AGENT_DIR` inherited from that profile.
pub fn omp_profile_flag_env(
    profile: &str,
    get: impl Fn(&str) -> Option<OsString>,
) -> Vec<(String, String)> {
    match normalize_omp_profile(profile) {
        Ok(Some(name)) => vec![("OMP_PROFILE".to_string(), name)],
        Ok(None) => vec![
            ("OMP_PROFILE".to_string(), String::new()),
            (
                "PI_PROFILE".to_string(),
                inherited_omp_profile(&get).unwrap_or_default(),
            ),
        ],
        // OMP refuses to start with it; pass it on so auto-wire reports it.
        Err(_) => vec![("OMP_PROFILE".to_string(), profile.to_string())],
    }
}

fn omp_profile_agent_dir(
    home: &Path,
    profile: &str,
    get: impl Fn(&str) -> Option<OsString>,
) -> PathBuf {
    omp_config_root(home, get)
        .join("profiles")
        .join(profile)
        .join("agent")
}

fn environment_session_dir_with(
    harness: ManagedHarness,
    home: Option<&Path>,
    omp_profile_flag: Option<&str>,
    get: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    let value = |name| env_dir_override(get(name));
    match harness {
        ManagedHarness::Claude => value("CLAUDE_CONFIG_DIR").map(|dir| dir.join("projects")),
        ManagedHarness::Codex => value("CODEX_HOME").map(|dir| dir.join("sessions")),
        // V2 keeps v1's `opencode.db` filename (other channels get
        // `opencode-<channel>.db`), so both adapters share one store.
        ManagedHarness::OpenCode | ManagedHarness::OpenCode2 => {
            value("XDG_DATA_HOME").map(|dir| dir.join("opencode"))
        }
        ManagedHarness::Pi => value("PI_CODING_AGENT_SESSION_DIR")
            .or_else(|| value("PI_CODING_AGENT_DIR").map(|dir| dir.join("sessions"))),
        ManagedHarness::Crush => None,
        // OMP reads `PI_CODING_AGENT_SESSION_DIR` as its `--session-dir`
        // default. A named profile needs the home to resolve, and an invalid
        // one makes OMP refuse to start, so neither has a store to point at.
        ManagedHarness::Omp => value("PI_CODING_AGENT_SESSION_DIR").or_else(|| match home {
            Some(home) => omp_sessions_dir(
                home,
                omp_profile_flag,
                &get,
                cfg!(any(target_os = "linux", target_os = "macos")),
                Path::exists,
            )
            .ok()
            // The adapter's default root already covers an unmoved store.
            .filter(|dir| *dir != home.join(".omp").join("agent").join("sessions")),
            None => match omp_profile(omp_profile_flag, &get) {
                Ok(None) => value("PI_CODING_AGENT_DIR").map(|dir| dir.join("sessions")),
                _ => None,
            },
        }),
        // Sessions live under `<KIMI_CODE_HOME>/sessions/<bucket>/<id>/`.
        ManagedHarness::Kimi => value("KIMI_CODE_HOME").map(|dir| dir.join("sessions")),
        // Command Code documents no session-root override. Its user store is
        // rooted below HOME and remains isolated when the wrapper runs with a
        // configured host home.
        ManagedHarness::CommandCode => None,
        ManagedHarness::Kiro => value("KIRO_HOME").map(|dir| dir.join("sessions/cli")),
        ManagedHarness::KiroV3 => value("KIRO_HOME").map(|dir| dir.join("sessions")),
        // Sessions live under `<GROK_HOME>/sessions/<encoded-cwd>/<id>/`.
        ManagedHarness::Grok => value("GROK_HOME").map(|dir| dir.join("sessions")),
        // `agy` exposes no environment override for its conversation store.
        ManagedHarness::Antigravity => None,
        // Sessions live under `<COPILOT_HOME>/session-state/<id>/`.
        ManagedHarness::Copilot => value("COPILOT_HOME").map(|dir| dir.join("session-state")),
        // `GEMINI_CLI_HOME` overrides `os.homedir()`, so sessions live under
        // `<GEMINI_CLI_HOME>/.gemini/tmp/<project>/chats/`.
        ManagedHarness::Gemini => value("GEMINI_CLI_HOME").map(|dir| dir.join(".gemini/tmp")),
        // Qwen Code's `Storage.getRuntimeBaseDir()` prefers
        // `QWEN_RUNTIME_DIR`, then `QWEN_HOME` (its whole `~/.qwen`), and
        // keeps sessions under `<base>/projects/<sanitized-cwd>/chats/`
        // (<https://github.com/QwenLM/qwen-code/blob/v0.29.6/packages/core/src/config/storage.ts>).
        ManagedHarness::Qwen => value("QWEN_RUNTIME_DIR")
            .or_else(|| value("QWEN_HOME"))
            .map(|dir| dir.join("projects")),
        // Sessions live under `<JUNIE_HOME>/sessions/<session-id>/`.
        ManagedHarness::Junie => value("JUNIE_HOME").map(|dir| dir.join("sessions")),
    }
}

fn positional_after_command(args: &[OsString], commands: &[&str]) -> Option<String> {
    let command = args.first()?.to_str()?;
    if !commands.contains(&command) {
        return None;
    }
    args.get(1)
        .and_then(|value| value.to_str())
        .filter(|value| !value.starts_with('-'))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn claude_yolo_also_forces_bypass_permissions_once() {
        let mut args = vec![OsString::from("--model"), OsString::from("opus")];
        apply_yolo(ManagedHarness::Claude, &mut args);
        apply_yolo(ManagedHarness::Claude, &mut args);
        assert_eq!(
            strings(&args),
            [
                "--model",
                "opus",
                "--dangerously-skip-permissions",
                "--settings",
                r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#,
            ]
        );
        // `--settings` permission arrays union with the other scopes, so an
        // empty `ask` would only suggest a protection it cannot provide.
        assert!(!strings(&args).iter().any(|arg| arg.contains("\"ask\"")));
    }

    #[test]
    fn non_claude_yolo_adds_no_claude_settings() {
        for harness in [ManagedHarness::Codex, ManagedHarness::Antigravity] {
            let mut args = Vec::new();
            apply_yolo(harness, &mut args);
            assert!(
                !strings(&args).iter().any(|arg| arg == "--settings"),
                "{} --yolo must not get Claude's settings",
                harness.as_str()
            );
        }
    }

    #[test]
    fn claude_generates_then_resumes_native_session() {
        let fresh = build_launch_plan(ManagedHarness::Claude, None, vec![], None).unwrap();
        let id = fresh.expected_session_id.clone().unwrap();
        assert_eq!(strings(&fresh.args), ["--session-id", id.as_str()]);

        let resumed = build_launch_plan(
            ManagedHarness::Claude,
            None,
            vec![OsString::from("--model"), OsString::from("opus")],
            Some(&id),
        )
        .unwrap();
        assert_eq!(
            strings(&resumed.args),
            ["--model", "opus", "--resume", id.as_str()]
        );
    }

    #[test]
    fn codex_resume_preserves_all_user_arguments_in_order() {
        let native = vec![
            OsString::from("--yolo"),
            OsString::from("-m"),
            OsString::from("gpt-5"),
            OsString::from("continue here"),
        ];
        let plan =
            build_launch_plan(ManagedHarness::Codex, None, native, Some("codex-id")).unwrap();
        assert_eq!(
            strings(&plan.args),
            [
                "resume",
                "codex-id",
                "--yolo",
                "-m",
                "gpt-5",
                "continue here"
            ]
        );
    }

    #[test]
    fn codex_exec_resume_uses_native_noninteractive_subcommand() {
        let native = vec![
            OsString::from("exec"),
            OsString::from("--json"),
            OsString::from("continue here"),
        ];
        let plan =
            build_launch_plan(ManagedHarness::Codex, None, native, Some("codex-id")).unwrap();
        assert_eq!(
            strings(&plan.args),
            ["exec", "resume", "codex-id", "--json", "continue here"]
        );
        assert_eq!(plan.mode, LaunchMode::Session);
    }

    /// `e`, `a` and `cloud-tasks` are Codex's own aliases for `exec`,
    /// `apply` and `cloud`, so they launch exactly like the full names.
    #[test]
    fn codex_subcommand_aliases_launch_like_their_full_names() {
        let native = vec![
            OsString::from("e"),
            OsString::from("--json"),
            OsString::from("continue here"),
        ];
        let plan =
            build_launch_plan(ManagedHarness::Codex, None, native, Some("codex-id")).unwrap();
        assert_eq!(
            strings(&plan.args),
            ["exec", "resume", "codex-id", "--json", "continue here"]
        );
        assert!(!allows_native_session_adoption(
            ManagedHarness::Codex,
            &[OsString::from("e"), OsString::from("continue here")]
        ));
        for alias in ["a", "cloud-tasks"] {
            let plan = build_launch_plan(
                ManagedHarness::Codex,
                None,
                vec![OsString::from(alias)],
                Some("codex-id"),
            )
            .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{alias}");
            assert_eq!(strings(&plan.args), [alias]);
        }
    }

    #[test]
    fn explicit_codex_exec_resume_wins() {
        let native = vec![
            OsString::from("exec"),
            OsString::from("resume"),
            OsString::from("chosen"),
            OsString::from("continue here"),
        ];
        let plan = build_launch_plan(ManagedHarness::Codex, None, native, Some("linked")).unwrap();
        assert_eq!(
            strings(&plan.args),
            ["exec", "resume", "chosen", "continue here"]
        );
        assert_eq!(plan.expected_session_id.as_deref(), Some("chosen"));
    }

    #[test]
    fn explicit_codex_exec_fork_leaves_the_new_session_id_unknown() {
        for command in ["exec", "e"] {
            let native = [command, "fork", "chosen", "try another approach"]
                .map(OsString::from)
                .to_vec();
            let plan =
                build_launch_plan(ManagedHarness::Codex, None, native.clone(), Some("linked"))
                    .unwrap();
            assert_eq!(plan.args, native);
            assert_eq!(plan.mode, LaunchMode::Session);
            assert_eq!(plan.expected_session_id, None);
        }
    }

    /// A non-UTF-8 argument ahead of the selector must not hide it. OS
    /// arguments are arbitrary byte strings, so nothing upstream can promise
    /// UTF-8; `has_native_session_selector` uses the resilient `has_flag` and
    /// still sees the flag, so a `flag_value` that gave up would leave the
    /// plan with no expected id and send a pinned run to post-exit transcript
    /// discovery.
    #[cfg(unix)]
    #[test]
    fn a_non_utf8_argument_does_not_hide_a_later_native_selector() {
        use std::os::unix::ffi::OsStringExt as _;

        let bad = OsString::from_vec(vec![0xff]);
        let plan = build_launch_plan(
            ManagedHarness::OpenCode,
            None,
            vec![
                bad,
                OsString::from("--session=chosen"),
                OsString::from("--auto"),
            ],
            Some("linked"),
        )
        .unwrap();
        assert_eq!(plan.expected_session_id.as_deref(), Some("chosen"));
        // Control: the same line without the stray byte already worked, so a
        // regression in the selector scan itself cannot pass this test.
        let clean = build_launch_plan(
            ManagedHarness::OpenCode,
            None,
            vec![OsString::from("--session=chosen"), OsString::from("--auto")],
            Some("linked"),
        )
        .unwrap();
        assert_eq!(
            plan.expected_session_id, clean.expected_session_id,
            "a stray byte must not change the selector the plan reads"
        );
    }

    #[test]
    fn explicit_native_selector_wins() {
        let plan = build_launch_plan(
            ManagedHarness::OpenCode,
            None,
            vec![OsString::from("--session=chosen"), OsString::from("--auto")],
            Some("linked"),
        )
        .unwrap();
        assert_eq!(strings(&plan.args), ["--session=chosen", "--auto"]);
        assert_eq!(plan.expected_session_id.as_deref(), Some("chosen"));
    }

    /// Claude Code resolves `--resume` by session id, session name, or the
    /// absolute path of a transcript:
    /// <https://code.claude.com/docs/en/sessions#resume-a-session>.
    #[test]
    fn claude_explicit_resume_identifies_a_session_only_by_exact_uuid() {
        let exact = "0cb916db-26aa-40f2-86b5-1ba81b225fd2";
        for (native, expected) in [
            (
                vec![OsString::from("--resume"), OsString::from(exact)],
                Some(exact),
            ),
            (vec![OsString::from(format!("-r={exact}"))], Some(exact)),
            (
                vec![OsString::from("--session-id"), OsString::from(exact)],
                Some(exact),
            ),
            // A name or a transcript path resolves natively; neither is the
            // id the session reports, so nothing is known before launch.
            (
                vec![OsString::from("--resume"), OsString::from("my-feature")],
                None,
            ),
            (
                vec![
                    OsString::from("--resume"),
                    OsString::from(format!("/tmp/sessions/{exact}.jsonl")),
                ],
                None,
            ),
            // `--session-id` names the id itself. A malformed one is kept so
            // the run refuses it instead of launching with no identity.
            (
                vec![OsString::from("--session-id"), OsString::from("chosen")],
                Some("chosen"),
            ),
            (vec![OsString::from("--continue")], None),
        ] {
            let plan =
                build_launch_plan(ManagedHarness::Claude, None, native.clone(), Some("linked"))
                    .unwrap();
            assert_eq!(plan.args, native, "{native:?} must stay byte-identical");
            assert_eq!(plan.expected_session_id.as_deref(), expected, "{native:?}");
        }
        // The privacy check on the original bytes still runs before the UUID
        // filter, so a selector that looks like a secret never launches.
        let bad = "sk-abcdefghijklmnopqrstuvwx";
        let refused = build_launch_plan(
            ManagedHarness::Claude,
            None,
            vec![OsString::from("--resume"), OsString::from(bad)],
            None,
        );
        assert!(refused.is_err(), "a dirty selector must be refused");
        assert!(!format!("{:#}", refused.unwrap_err()).contains(bad));
    }

    #[test]
    fn adoption_is_only_allowed_for_session_launches_without_a_selector() {
        assert!(allows_native_session_adoption(
            ManagedHarness::Codex,
            &[OsString::from("--yolo")]
        ));
        assert!(allows_native_session_adoption(
            ManagedHarness::OpenCode,
            &[OsString::from("--auto")]
        ));
        assert!(!allows_native_session_adoption(
            ManagedHarness::Codex,
            &[OsString::from("resume")]
        ));
        assert!(!allows_native_session_adoption(
            ManagedHarness::Claude,
            &[OsString::from("--continue")]
        ));
        assert!(!allows_native_session_adoption(
            ManagedHarness::Pi,
            &[OsString::from("--no-session")]
        ));
        assert!(!allows_native_session_adoption(
            ManagedHarness::Codex,
            &[OsString::from("login")]
        ));
        assert!(!allows_native_session_adoption(
            ManagedHarness::Codex,
            &[OsString::from("exec"), OsString::from("continue here")]
        ));
        assert!(!allows_native_session_adoption(
            ManagedHarness::Claude,
            &[OsString::from("--print"), OsString::from("continue here")]
        ));
        assert!(!allows_native_session_adoption(
            ManagedHarness::OpenCode,
            &[OsString::from("run"), OsString::from("continue here")]
        ));
        assert!(!allows_native_session_adoption(
            ManagedHarness::CommandCode,
            &[OsString::from("--print"), OsString::from("continue here")]
        ));
    }

    #[test]
    fn opencode_version_parser_accepts_strict_and_decorated_versions() {
        for (output, expected) in [
            ("1.18.34", OpenCodeDialect::V1),
            ("v2.0.23", OpenCodeDialect::V2),
            ("OpenCode v2.0.23 (build abc)", OpenCodeDialect::V2),
            ("opencode 1.18.34-beta.1", OpenCodeDialect::V1),
        ] {
            assert_eq!(
                OpenCodeDialect::parse_version_output(output).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn opencode_version_parser_rejects_malformed_and_unsupported_versions() {
        for output in ["2", "2.0", "latest", "version 2.x", "1.2.3 2.0.0"] {
            assert!(
                OpenCodeDialect::parse_version_output(output).is_err(),
                "{output}"
            );
        }
        let error = OpenCodeDialect::parse_version_output("3.0.0")
            .unwrap_err()
            .to_string();
        assert!(error.contains("major 3 is not supported"), "{error}");
    }

    #[test]
    fn post_run_prompt_is_limited_to_interactive_session_invocations() {
        assert!(is_interactive_session_invocation(
            ManagedHarness::Codex,
            &[OsString::from("resume"), OsString::from("chosen")]
        ));
        assert!(!is_interactive_session_invocation(
            ManagedHarness::Codex,
            &[OsString::from("exec"), OsString::from("continue here")]
        ));
        assert!(!is_interactive_session_invocation(
            ManagedHarness::Claude,
            &[OsString::from("--print"), OsString::from("continue here")]
        ));
        assert!(!is_interactive_session_invocation(
            ManagedHarness::Pi,
            &[OsString::from("--no-session")]
        ));
        assert!(is_interactive_session_invocation(
            ManagedHarness::Claude,
            &[OsString::from("--model"), OsString::from("opus")]
        ));
    }

    #[test]
    fn opencode2_shares_v1_session_contract_with_its_own_binary() {
        for name in ["opencode2", "opencode-v2", "open-code2"] {
            assert_eq!(
                ManagedHarness::from_name(name),
                Some(ManagedHarness::OpenCode2)
            );
        }
        let compatibility = ManagedHarness::OpenCode2;
        // Same store, same kind, same flags — only the executable differs,
        // so `run opencode2` resumes v1 sessions and vice versa.
        assert_eq!(compatibility.executable(), "opencode2");
        assert_eq!(compatibility.as_str(), "opencode2");
        assert_eq!(compatibility.agent_kind(), AgentKind::OpenCode);
        assert_eq!(ManagedHarness::OpenCode.agent_kind(), AgentKind::OpenCode);

        let plan = build_launch_plan(
            compatibility,
            None,
            vec![OsString::from("run"), OsString::from("continue here")],
            Some("shared-id"),
        )
        .unwrap();
        assert_eq!(
            strings(&plan.args),
            ["run", "--session", "shared-id", "continue here"]
        );
        assert_eq!(plan.expected_session_id.as_deref(), Some("shared-id"));

        let mut yolo = Vec::new();
        apply_yolo(compatibility, &mut yolo);
        apply_yolo(compatibility, &mut yolo);
        assert_eq!(strings(&yolo), ["--auto"]);

        assert!(allows_native_session_adoption(
            compatibility,
            &[OsString::from("--auto")]
        ));
        assert!(!allows_native_session_adoption(
            compatibility,
            &[OsString::from("run"), OsString::from("continue here")]
        ));

        for utility in ["service", "api", "auth"] {
            let plan = build_launch_plan(
                compatibility,
                None,
                vec![OsString::from(utility)],
                Some("shared-id"),
            )
            .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{utility}");
        }
        // `mini` is the interactive UI, not a utility: it stays
        // session-bearing.
        let mini = build_launch_plan(
            compatibility,
            None,
            vec![OsString::from("mini")],
            Some("shared-id"),
        )
        .unwrap();
        assert_eq!(mini.mode, LaunchMode::Session);
    }

    #[test]
    fn opencode_resume_places_selector_after_run_subcommand() {
        let plan = build_launch_plan(
            ManagedHarness::OpenCode,
            None,
            vec![OsString::from("run"), OsString::from("continue here")],
            Some("open-code-id"),
        )
        .unwrap();
        assert_eq!(
            strings(&plan.args),
            ["run", "--session", "open-code-id", "continue here"]
        );
        assert_eq!(plan.expected_session_id.as_deref(), Some("open-code-id"));
    }

    #[test]
    fn pi_generates_then_resumes_native_session() {
        let fresh = build_launch_plan(
            ManagedHarness::Pi,
            None,
            vec![OsString::from("continue here")],
            None,
        )
        .unwrap();
        let id = fresh.expected_session_id.clone().unwrap();
        assert_eq!(
            strings(&fresh.args),
            ["continue here", "--session-id", id.as_str()]
        );

        let resumed = build_launch_plan(
            ManagedHarness::Pi,
            None,
            vec![OsString::from("continue here")],
            Some(&id),
        )
        .unwrap();
        assert_eq!(
            strings(&resumed.args),
            ["continue here", "--session", id.as_str()]
        );
    }

    #[test]
    fn crush_resumes_linked_session_and_observes_data_directory() {
        let plan = build_launch_plan(
            ManagedHarness::Crush,
            None,
            vec![
                OsString::from("--data-dir"),
                OsString::from("/tmp/crush-data"),
            ],
            Some("crush-id"),
        )
        .unwrap();
        assert_eq!(
            strings(&plan.args),
            ["--session", "crush-id", "--data-dir", "/tmp/crush-data"]
        );
        assert_eq!(plan.expected_session_id.as_deref(), Some("crush-id"));
        assert_eq!(
            plan.session_dir.as_deref(),
            Some(std::path::Path::new("/tmp/crush-data"))
        );
    }

    #[test]
    fn wrapper_yolo_uses_each_harness_native_flag_without_duplicates() {
        // Claude adds `--settings` too: `claude_yolo_also_forces_bypass_permissions_once`.
        for (harness, expected) in [
            (
                ManagedHarness::Codex,
                Some("--dangerously-bypass-approvals-and-sandbox"),
            ),
            (ManagedHarness::OpenCode, Some("--auto")),
            (ManagedHarness::Pi, Some("--approve")),
            (ManagedHarness::Crush, Some("--yolo")),
            (ManagedHarness::Omp, None),
            (ManagedHarness::Kimi, Some("--yolo")),
            (ManagedHarness::CommandCode, Some("--yolo")),
            (ManagedHarness::Grok, Some("--yolo")),
            (
                ManagedHarness::Antigravity,
                Some("--dangerously-skip-permissions"),
            ),
            (ManagedHarness::Copilot, Some("--yolo")),
        ] {
            let mut args = Vec::new();
            apply_yolo(harness, &mut args);
            apply_yolo(harness, &mut args);
            assert_eq!(
                strings(&args),
                expected.into_iter().collect::<Vec<_>>(),
                "{} yolo mapping",
                harness.as_str()
            );
        }
    }

    #[test]
    fn managed_opencode_uses_a_private_server_by_default() {
        let mut interactive = Vec::new();
        assert!(apply_opencode_private_server(
            ManagedHarness::OpenCode2,
            &mut interactive
        ));
        assert_eq!(strings(&interactive), ["--standalone"]);

        let mut run = ["run", "inspect this checkout"]
            .map(OsString::from)
            .to_vec();
        assert!(apply_opencode_private_server(
            ManagedHarness::OpenCode2,
            &mut run
        ));
        assert_eq!(
            strings(&run),
            ["run", "inspect this checkout", "--standalone"]
        );

        let mut separated = ["run", "--", "--literal prompt"]
            .map(OsString::from)
            .to_vec();
        assert!(apply_opencode_private_server(
            ManagedHarness::OpenCode2,
            &mut separated
        ));
        assert_eq!(
            strings(&separated),
            ["run", "--standalone", "--", "--literal prompt"]
        );
    }

    #[test]
    fn managed_opencode_preserves_explicit_server_selection() {
        for original in [
            vec!["--standalone"],
            vec!["--server", "http://127.0.0.1:4096"],
            vec!["run", "--server=http://127.0.0.1:4096", "inspect"],
        ] {
            let mut args = original.iter().map(OsString::from).collect::<Vec<_>>();
            assert!(!apply_opencode_private_server(
                ManagedHarness::OpenCode2,
                &mut args
            ));
            assert_eq!(strings(&args), original);
        }
    }

    #[test]
    fn opencode_private_server_ignores_utilities_and_other_harnesses() {
        let mut service = ["service", "status"].map(OsString::from).to_vec();
        assert!(!apply_opencode_private_server(
            ManagedHarness::OpenCode2,
            &mut service
        ));
        assert_eq!(strings(&service), ["service", "status"]);

        let mut codex = Vec::new();
        assert!(!apply_opencode_private_server(
            ManagedHarness::Codex,
            &mut codex
        ));
        assert!(codex.is_empty());

        let mut opencode_v1 = Vec::new();
        assert!(!apply_opencode_private_server(
            ManagedHarness::OpenCode,
            &mut opencode_v1
        ));
        assert!(opencode_v1.is_empty());
    }

    #[test]
    fn codex_utilities_bypass_a_linked_session() {
        let harness = ManagedHarness::Codex;
        for args in [
            &["agents"][..],
            &["queue", "--thread", "other-id", "--message", "hello"],
            &["migrate-rollouts", "--json"],
            &["migrate-nfs-db"],
        ] {
            let native = args.iter().map(OsString::from).collect::<Vec<_>>();
            let plan = build_launch_plan(harness, None, native.clone(), Some("linked-id")).unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{args:?}");
            assert_eq!(plan.args, native);
            assert_eq!(plan.expected_session_id, None);
            assert!(!allows_native_session_adoption(harness, &native));
            assert_eq!(codex_no_daemon_position(harness, &native), None);
        }
    }

    #[test]
    fn managed_codex_leaves_the_shared_daemon_only_for_its_own_sessions() {
        let position = |harness, args: &[&str]| {
            let args = args.iter().map(OsString::from).collect::<Vec<_>>();
            codex_no_daemon_position(harness, &args)
        };
        for (args, expected) in [
            (&[][..], Some(0)),
            (&["fix the bug"][..], Some(0)),
            (&["-m", "some-model"][..], Some(0)),
            (&["resume", "codex-id"][..], Some(1)),
            (&["fork", "--last"][..], Some(1)),
            (&["exec", "inspect"][..], None),
            (&["e", "inspect"][..], None),
            (&["agents"][..], None),
            (&["queue", "codex-id"][..], None),
            (&["app-server", "daemon", "stop"][..], None),
            (&["--no-daemon"][..], None),
            (&["resume", "--remote", "ws://127.0.0.1:4500"][..], None),
            (&["--remote=ws://127.0.0.1:4500"][..], None),
        ] {
            assert_eq!(position(ManagedHarness::Codex, args), expected, "{args:?}");
        }
        assert_eq!(position(ManagedHarness::Claude, &[]), None);
    }

    #[test]
    fn command_code_resumes_exactly_and_preserves_native_arguments() {
        let fresh = build_launch_plan(
            ManagedHarness::CommandCode,
            None,
            vec![OsString::from("--model"), OsString::from("model-id")],
            None,
        )
        .unwrap();
        assert_eq!(strings(&fresh.args), ["--model", "model-id"]);
        assert_eq!(fresh.expected_session_id, None);

        let id = "7c1d5698-204a-4c0f-ae9c-43db7fc4e41d";
        let resumed = build_launch_plan(
            ManagedHarness::CommandCode,
            None,
            vec![OsString::from("--model"), OsString::from("model-id")],
            Some(id),
        )
        .unwrap();
        assert_eq!(
            strings(&resumed.args),
            ["--model", "model-id", "--session", id]
        );
        assert_eq!(resumed.expected_session_id.as_deref(), Some(id));
    }

    #[test]
    fn command_code_explicit_selectors_and_utilities_are_not_overridden() {
        let id = "2cce5126-f57d-4ddd-8f66-e5bb409f60db";
        let exact = build_launch_plan(
            ManagedHarness::CommandCode,
            None,
            vec![OsString::from("--session"), OsString::from(id)],
            Some("7c1d5698-204a-4c0f-ae9c-43db7fc4e41d"),
        )
        .unwrap();
        assert_eq!(strings(&exact.args), ["--session", id]);
        assert_eq!(exact.expected_session_id.as_deref(), Some(id));

        let named = build_launch_plan(
            ManagedHarness::CommandCode,
            None,
            vec![OsString::from("--resume=auth refactor")],
            Some("7c1d5698-204a-4c0f-ae9c-43db7fc4e41d"),
        )
        .unwrap();
        assert_eq!(strings(&named.args), ["--resume=auth refactor"]);
        assert_eq!(named.expected_session_id, None);

        for args in [
            vec![OsString::from("mcp"), OsString::from("list")],
            vec![OsString::from("--no-session")],
            vec![OsString::from("--list-models")],
        ] {
            let plan = build_launch_plan(ManagedHarness::CommandCode, None, args.clone(), Some(id))
                .unwrap();
            assert_eq!(plan.args, args);
            assert_eq!(plan.mode, LaunchMode::Passthrough);
        }
    }

    #[test]
    fn command_code_yolo_recognizes_only_equivalent_dangerous_modes() {
        let mut alias = vec![OsString::from("--dangerously-skip-permissions")];
        apply_yolo(ManagedHarness::CommandCode, &mut alias);
        assert_eq!(strings(&alias), ["--dangerously-skip-permissions"]);

        let mut narrower = vec![OsString::from("--auto-accept")];
        apply_yolo(ManagedHarness::CommandCode, &mut narrower);
        assert_eq!(strings(&narrower), ["--auto-accept", "--yolo"]);
    }

    #[test]
    fn omp_resume_uses_equals_form_without_reordering_native_args() {
        let plan = build_launch_plan(
            ManagedHarness::Omp,
            None,
            vec![OsString::from("--yolo"), OsString::from("continue here")],
            Some("omp-id"),
        )
        .unwrap();
        assert_eq!(
            strings(&plan.args),
            ["--yolo", "continue here", "--resume=omp-id"]
        );
        assert_eq!(plan.expected_session_id.as_deref(), Some("omp-id"));
    }

    #[test]
    fn pi_family_session_directory_is_observed_without_changing_native_argv() {
        let pi_args = vec![
            OsString::from("--session-dir"),
            OsString::from("/tmp/pi sessions"),
            OsString::from("continue here"),
        ];
        let pi = build_launch_plan(ManagedHarness::Pi, None, pi_args.clone(), None).unwrap();
        assert_eq!(
            pi.session_dir.as_deref(),
            Some(std::path::Path::new("/tmp/pi sessions"))
        );
        assert_eq!(&pi.args[..pi_args.len()], pi_args);

        let omp = build_launch_plan(
            ManagedHarness::Omp,
            None,
            vec![OsString::from("--session-dir=/tmp/omp")],
            None,
        )
        .unwrap();
        assert_eq!(
            omp.session_dir.as_deref(),
            Some(std::path::Path::new("/tmp/omp"))
        );
    }

    #[test]
    fn native_store_environment_overrides_match_harness_layouts() {
        let get = |name: &str| match name {
            "CLAUDE_CONFIG_DIR" => Some(OsString::from("/stores/claude")),
            "CODEX_HOME" => Some(OsString::from("/stores/codex")),
            "XDG_DATA_HOME" => Some(OsString::from("/stores/xdg")),
            "PI_CODING_AGENT_DIR" => Some(OsString::from("/stores/pi-family")),
            _ => None,
        };
        assert_eq!(
            environment_session_dir_with(ManagedHarness::Claude, None, None, get).as_deref(),
            Some(std::path::Path::new("/stores/claude/projects"))
        );
        assert_eq!(
            environment_session_dir_with(ManagedHarness::Codex, None, None, get).as_deref(),
            Some(std::path::Path::new("/stores/codex/sessions"))
        );
        assert_eq!(
            environment_session_dir_with(ManagedHarness::OpenCode, None, None, get).as_deref(),
            Some(std::path::Path::new("/stores/xdg/opencode"))
        );
        assert_eq!(
            environment_session_dir_with(ManagedHarness::Omp, None, None, get).as_deref(),
            Some(std::path::Path::new("/stores/pi-family/sessions"))
        );
    }

    fn git_init(dir: &Path) {
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(dir)
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// Only Crush's global config names: the global JSON files under the temp
    /// root, never the developer's.
    fn crush_env(root: &Path) -> impl Fn(&str) -> Option<OsString> + use<> {
        let config = root.join("global-config").into_os_string();
        let data = root.join("global-data").into_os_string();
        move |name| match name {
            "CRUSH_GLOBAL_CONFIG" => Some(config.clone()),
            "CRUSH_GLOBAL_DATA" => Some(data.clone()),
            _ => None,
        }
    }

    /// Without `--data-dir` Crush keeps `crush.db` in the closest `.crush`
    /// between the working directory and the git worktree root, not always
    /// in `<cwd>/.crush`; outside a worktree it looks only in the cwd.
    #[test]
    fn crush_data_dir_takes_the_closest_crush_dir_in_the_worktree() {
        let root = ai_memory_test_support::tempdir_outside_any_checkout();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        let cwd = repo.join("sub").join("deep");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir(root.join(".crush")).unwrap();
        let resolve = |cwd: &Path| crush_data_dir(cwd, &home, crush_env(&root));

        // `<root>/.crush` is above the cwd but outside any worktree bound.
        assert_eq!(resolve(&cwd), cwd.join(".crush"));
        git_init(&repo);
        assert_eq!(
            resolve(&cwd),
            cwd.join(".crush"),
            "the walk stops at the worktree root"
        );
        std::fs::create_dir(repo.join(".crush")).unwrap();
        assert_eq!(resolve(&cwd), repo.join(".crush"));
        std::fs::create_dir(repo.join("sub").join(".crush")).unwrap();
        assert_eq!(resolve(&cwd), repo.join("sub").join(".crush"));
    }

    /// A `.crush` directly in the home is Crush's global state, never a
    /// project's data dir.
    #[test]
    fn crush_data_dir_skips_a_crush_dir_in_the_home() {
        let root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let home = root.join("home");
        let cwd = home.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        git_init(&home);
        std::fs::create_dir(home.join(".crush")).unwrap();
        assert_eq!(
            crush_data_dir(&cwd, &home, crush_env(&root)),
            cwd.join(".crush")
        );
    }

    /// `options.data_directory` wins over the lookup. Later configs override
    /// earlier ones: the global JSON files, then the project's from the
    /// worktree root down, `.crush.json` over `crush.json` in one directory.
    /// A relative value is taken against the cwd and an empty one falls back
    /// to the lookup.
    #[test]
    fn crush_data_dir_follows_data_directory_in_crush_configs() {
        let root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        let cwd = repo.join("sub");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        git_init(&repo);
        let write = |file: &Path, dir: &str| {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(
                file,
                serde_json::json!({"options": {"data_directory": dir}}).to_string(),
            )
            .unwrap();
        };
        let resolve = || crush_data_dir(&cwd, &home, crush_env(&root));

        write(
            &root.join("global-config").join("crush.json"),
            "/from/global",
        );
        assert_eq!(resolve(), Path::new("/from/global"));
        write(&root.join("global-data").join("crush.json"), "/from/data");
        assert_eq!(resolve(), Path::new("/from/data"));
        write(&repo.join(".crush.json"), "/from/repo-hidden");
        write(&repo.join("crush.json"), "/from/repo");
        assert_eq!(resolve(), Path::new("/from/repo-hidden"));
        write(&cwd.join("crush.json"), "state/../store");
        assert_eq!(resolve(), cwd.join("store"));
        write(&cwd.join("crush.json"), "");
        std::fs::create_dir(repo.join(".crush")).unwrap();
        assert_eq!(resolve(), repo.join(".crush"));
    }

    /// The launch plan carries the resolved Crush store when it knows where
    /// the launch runs; `--data-dir` still wins.
    #[test]
    fn crush_launch_plan_resolves_the_data_dir_from_the_launch_dir() {
        let root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let repo = root.join("repo");
        let cwd = repo.join("sub");
        std::fs::create_dir_all(&cwd).unwrap();
        git_init(&repo);
        std::fs::create_dir(repo.join(".crush")).unwrap();
        let env = [
            (
                "CRUSH_GLOBAL_CONFIG".to_string(),
                root.join("global-config").display().to_string(),
            ),
            (
                "CRUSH_GLOBAL_DATA".to_string(),
                root.join("global-data").display().to_string(),
            ),
        ];
        let plan = |args: Vec<OsString>| {
            build_launch_plan_with_env(
                ManagedHarness::Crush,
                None,
                args,
                None,
                &env,
                Some(LaunchRoots {
                    home: &root,
                    cwd: &cwd,
                }),
            )
            .unwrap()
            .session_dir
        };
        assert_eq!(plan(Vec::new()), Some(repo.join(".crush")));
        assert_eq!(
            plan(vec![
                OsString::from("--data-dir"),
                OsString::from("/pinned")
            ]),
            Some(PathBuf::from("/pinned"))
        );
    }

    fn env_of(pairs: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
        let pairs = pairs.to_vec();
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn omp_profile_flag_reads_only_a_leading_profile() {
        let flag =
            |args: &[&str]| omp_profile_flag(&args.iter().map(OsString::from).collect::<Vec<_>>());
        assert_eq!(flag(&["--profile", "work"]).as_deref(), Some("work"));
        assert_eq!(
            flag(&["--profile=work", "--model", "x"]).as_deref(),
            Some("work")
        );
        assert_eq!(
            flag(&["launch", "--profile", "work"]).as_deref(),
            Some("work")
        );
        // OMP itself does not select a profile from any of these.
        assert_eq!(flag(&["grep", "--profile", "foo"]), None);
        assert_eq!(flag(&["--system-prompt", "--profile", "foo"]), None);
        assert_eq!(flag(&["--", "--profile", "foo"]), None);
        assert_eq!(flag(&["--profile", "--print"]), None);
        assert_eq!(flag(&["--profile="]), None);
        // Ambiguous without OMP's flag tables, so the environment decides.
        assert_eq!(flag(&["--model", "x", "--profile", "work"]), None);
        // OMP keeps the last `--profile`.
        assert_eq!(
            flag(&["--profile", "work", "--profile=personal"]).as_deref(),
            Some("personal")
        );
        assert_eq!(
            flag(&["--profile", "work", "--model", "x", "--profile", "b"]),
            None
        );
    }

    /// A `PI_CODING_AGENT_DIR` that a parent OMP derived for its profile is
    /// dropped once the default profile is back in charge, as OMP does; any
    /// other value is still honored.
    #[test]
    fn omp_default_profile_drops_a_profile_derived_agent_dir() {
        let home = Path::new("/home/me");
        let derived = "/home/me/.omp/profiles/work/agent";
        let default = home.join(".omp/agent");
        let dir = |explicit: Option<&str>, pairs: &[(&'static str, &'static str)]| {
            omp_agent_dir(home, explicit, env_of(pairs)).unwrap()
        };
        let inherited = [
            ("OMP_PROFILE", ""),
            ("PI_PROFILE", "work"),
            ("PI_CODING_AGENT_DIR", derived),
        ];
        assert_eq!(dir(None, &inherited), default);
        assert_eq!(
            dir(
                None,
                &[
                    ("OMP_PROFILE", ""),
                    ("PI_PROFILE", "work"),
                    ("PI_CONFIG_DIR", ".cfg"),
                    ("PI_CODING_AGENT_DIR", "/home/me/.cfg/profiles/work/agent")
                ]
            ),
            PathBuf::from("/home/me/.cfg/agent"),
            "the derived dir follows PI_CONFIG_DIR"
        );
        assert_eq!(
            dir(
                Some("default"),
                &[("OMP_PROFILE", "work"), ("PI_CODING_AGENT_DIR", derived)]
            ),
            default
        );
        assert_eq!(
            dir(
                None,
                &[
                    ("OMP_PROFILE", ""),
                    ("PI_PROFILE", "work"),
                    ("PI_CODING_AGENT_DIR", "/custom")
                ]
            ),
            PathBuf::from("/custom")
        );
        assert_eq!(
            dir(None, &[("PI_CODING_AGENT_DIR", derived)]),
            PathBuf::from(derived),
            "without an inherited profile the override is the user's own"
        );
        assert_eq!(
            environment_session_dir_with(ManagedHarness::Omp, Some(home), None, env_of(&inherited)),
            None
        );
    }

    /// OMP keeps sessions in its agent dir: a named profile owns
    /// `~/.omp/profiles/<name>/agent` and ignores `PI_CODING_AGENT_DIR`,
    /// `--profile` beats `OMP_PROFILE`, and `PI_CODING_AGENT_SESSION_DIR`
    /// (OMP's `--session-dir` default) beats both.
    #[test]
    fn omp_session_dir_follows_profile_and_session_env() {
        let home = Path::new("/home/me");
        let profile = |name: &str| home.join(".omp/profiles").join(name).join("agent/sessions");
        let resolve = |flag: Option<&str>, pairs: &[(&'static str, &'static str)]| {
            environment_session_dir_with(ManagedHarness::Omp, Some(home), flag, env_of(pairs))
        };
        assert_eq!(
            resolve(None, &[("OMP_PROFILE", "work")]),
            Some(profile("work"))
        );
        assert_eq!(
            resolve(
                None,
                &[("OMP_PROFILE", "work"), ("PI_CODING_AGENT_DIR", "/x")]
            ),
            Some(profile("work"))
        );
        assert_eq!(
            resolve(None, &[("PI_PROFILE", "work")]),
            Some(profile("work"))
        );
        assert_eq!(
            resolve(Some("work"), &[("OMP_PROFILE", "other")]),
            Some(profile("work"))
        );
        assert_eq!(
            resolve(
                Some("default"),
                &[("OMP_PROFILE", "other"), ("PI_CODING_AGENT_DIR", "/x")]
            ),
            Some(PathBuf::from("/x/sessions"))
        );
        assert_eq!(
            resolve(
                None,
                &[
                    ("PI_CODING_AGENT_SESSION_DIR", "/s"),
                    ("OMP_PROFILE", "work")
                ]
            ),
            Some(PathBuf::from("/s"))
        );
        // No home, or a profile OMP refuses to start with: nothing to point at.
        assert_eq!(
            environment_session_dir_with(
                ManagedHarness::Omp,
                None,
                None,
                env_of(&[("OMP_PROFILE", "work")])
            ),
            None
        );
        assert_eq!(resolve(None, &[("OMP_PROFILE", "Work")]), None);

        let plan = build_launch_plan_with_env(
            ManagedHarness::Omp,
            None,
            vec![OsString::from("--profile"), OsString::from("work")],
            None,
            &[
                ("PI_CODING_AGENT_DIR".to_string(), "/x".to_string()),
                // Blank masks whatever the developer's shell exports.
                ("PI_CODING_AGENT_SESSION_DIR".to_string(), String::new()),
                ("PI_CONFIG_DIR".to_string(), String::new()),
                ("XDG_DATA_HOME".to_string(), String::new()),
            ],
            Some(LaunchRoots { home, cwd: home }),
        )
        .unwrap();
        assert_eq!(plan.session_dir, Some(profile("work")));
    }

    /// OMP joins `PI_CONFIG_DIR` under the home with Node's `path.join`: an
    /// absolute value stays under the home, `..` walks up, `~` is literal,
    /// and a blank value keeps `.omp`.
    #[test]
    fn omp_config_root_renames_like_node_path_join() {
        let home = Path::new("/home/me");
        for (value, expected) in [
            (".omp-alt", "/home/me/.omp-alt"),
            ("/abs/cfg", "/home/me/abs/cfg"),
            ("../sib", "/home/sib"),
            ("~/.x", "/home/me/~/.x"),
            ("./cfg/", "/home/me/cfg"),
            ("", "/home/me/.omp"),
            ("  ", "/home/me/.omp"),
        ] {
            let env = |name: &str| (name == "PI_CONFIG_DIR").then(|| OsString::from(value));
            assert_eq!(
                omp_config_root(home, env),
                PathBuf::from(expected),
                "{value:?}"
            );
            assert_eq!(
                omp_agent_dir(home, Some("work"), env).unwrap(),
                PathBuf::from(expected).join("profiles/work/agent"),
                "{value:?}"
            );
        }
        assert_eq!(omp_config_root(home, |_| None), home.join(".omp"));
        assert_eq!(
            environment_session_dir_with(
                ManagedHarness::Omp,
                Some(home),
                None,
                env_of(&[("PI_CONFIG_DIR", ".cfg")])
            ),
            Some(PathBuf::from("/home/me/.cfg/agent/sessions"))
        );
    }

    #[test]
    fn clean_path_folds_like_go_filepath_clean() {
        for (raw, expected) in [
            ("/a/b/../c", "/a/c"),
            ("/a/./b/", "/a/b"),
            ("/..", "/"),
            ("a/../..", ".."),
            ("", "."),
            ("./", "."),
        ] {
            assert_eq!(
                clean_path(Path::new(raw)),
                PathBuf::from(expected),
                "{raw:?}"
            );
        }
    }

    /// `omp --profile default` keeps the profile the environment named, so
    /// an agent dir inherited from that profile is still dropped.
    #[test]
    fn omp_profile_flag_env_keeps_the_inherited_profile_for_default() {
        let home = Path::new("/home/me");
        let resolve = |pairs: Vec<(String, String)>| {
            let inherited = env_of(&[
                ("OMP_PROFILE", "work"),
                ("PI_CODING_AGENT_DIR", "/home/me/.omp/profiles/work/agent"),
            ]);
            let merged = move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| OsString::from(value))
                    .or_else(|| inherited(name))
            };
            omp_agent_dir(home, None, merged).unwrap()
        };
        assert_eq!(
            resolve(omp_profile_flag_env(
                "default",
                env_of(&[("OMP_PROFILE", "work")])
            )),
            home.join(".omp/agent")
        );
        assert_eq!(
            resolve(omp_profile_flag_env("other", |_| None)),
            home.join(".omp/profiles/other/agent")
        );
        assert_eq!(
            omp_profile_flag_env("Bad", |_| None),
            vec![("OMP_PROFILE".to_string(), "Bad".to_string())],
            "an invalid name is passed on for the resolver to refuse"
        );
    }

    /// OMP resolves `PI_CODING_AGENT_DIR` before deciding whether it moved the
    /// agent dir, so `..` or a relative spelling of the default still counts
    /// as the default location and keeps XDG sessions.
    #[cfg(unix)]
    #[test]
    fn omp_xdg_sessions_compare_the_resolved_agent_dir() {
        let exists = |path: &Path| path == Path::new("/xdg/omp");
        let sessions = |pairs: &[(&'static str, &'static str)], home: &Path| {
            omp_sessions_dir(home, None, env_of(pairs), true, exists).unwrap()
        };
        let home = Path::new("/home/me");
        assert_eq!(
            sessions(
                &[
                    ("XDG_DATA_HOME", "/xdg"),
                    ("PI_CODING_AGENT_DIR", "/home/me/.omp/../.omp/agent")
                ],
                home
            ),
            PathBuf::from("/xdg/omp/sessions")
        );
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(
            sessions(
                &[
                    ("XDG_DATA_HOME", "/xdg"),
                    ("PI_CODING_AGENT_DIR", ".omp/agent")
                ],
                &cwd
            ),
            PathBuf::from("/xdg/omp/sessions"),
            "a relative override resolves against the working directory"
        );
    }

    /// Node's `path.win32.join` keeps a drive or UNC prefix of `PI_CONFIG_DIR`
    /// as plain segments under the home.
    #[cfg(windows)]
    #[test]
    fn omp_config_root_keeps_windows_prefixes_like_node() {
        let home = Path::new(r"C:\Users\me");
        for (value, expected) in [
            (r"\\server\share\omp", r"C:\Users\me\server\share\omp"),
            (r"D:\cfg", r"C:\Users\me\D:\cfg"),
        ] {
            let env = |name: &str| (name == "PI_CONFIG_DIR").then(|| OsString::from(value));
            assert_eq!(
                omp_config_root(home, env),
                PathBuf::from(expected),
                "{value}"
            );
        }
    }

    /// On Linux and macOS, OMP moves sessions (only sessions) under
    /// `$XDG_DATA_HOME/omp` once that directory exists, unless
    /// `PI_CODING_AGENT_DIR` moved the agent dir away from its default.
    #[cfg(unix)]
    #[test]
    fn omp_sessions_dir_follows_xdg_data_home() {
        let home = Path::new("/home/me");
        let existing = ["/xdg/omp", "/xdg2/omp/profiles/work", "/xdg3/omp"];
        let exists = |path: &Path| existing.iter().any(|dir| path == Path::new(dir));
        let sessions =
            |explicit: Option<&str>, pairs: &[(&'static str, &'static str)], xdg_platform: bool| {
                omp_sessions_dir(home, explicit, env_of(pairs), xdg_platform, exists).unwrap()
            };
        let xdg = [("XDG_DATA_HOME", "/xdg")];
        assert_eq!(
            sessions(None, &xdg, true),
            PathBuf::from("/xdg/omp/sessions")
        );
        assert_eq!(
            sessions(None, &xdg, false),
            home.join(".omp/agent/sessions"),
            "Windows keeps the agent dir"
        );
        assert_eq!(
            sessions(None, &[("XDG_DATA_HOME", "/missing")], true),
            home.join(".omp/agent/sessions")
        );
        assert_eq!(
            sessions(None, &[], true),
            home.join(".omp/agent/sessions"),
            "no ~/.local/share fallback"
        );
        assert_eq!(
            sessions(Some("work"), &xdg, true),
            home.join(".omp/profiles/work/agent/sessions"),
            "a profile keys on its own XDG dir, not the app root"
        );
        assert_eq!(
            sessions(Some("work"), &[("XDG_DATA_HOME", "/xdg2")], true),
            PathBuf::from("/xdg2/omp/profiles/work/sessions")
        );
        assert_eq!(
            sessions(
                None,
                &[
                    ("XDG_DATA_HOME", "/xdg"),
                    ("PI_CODING_AGENT_DIR", "/custom")
                ],
                true
            ),
            PathBuf::from("/custom/sessions"),
            "a relocated agent dir keeps its sessions"
        );
        assert_eq!(
            sessions(
                None,
                &[
                    ("XDG_DATA_HOME", "/xdg"),
                    ("PI_CODING_AGENT_DIR", "/home/me/.omp/agent/")
                ],
                true
            ),
            PathBuf::from("/xdg/omp/sessions"),
            "an override naming the default location is not a relocation"
        );
        assert_eq!(
            sessions(
                None,
                &[("XDG_DATA_HOME", "/xdg3"), ("PI_CONFIG_DIR", ".cfg")],
                true
            ),
            PathBuf::from("/xdg3/omp/sessions"),
            "PI_CONFIG_DIR does not rename the XDG app dir"
        );
        let probed = std::cell::Cell::new(false);
        let _ = omp_sessions_dir(
            home,
            None,
            env_of(&[("XDG_DATA_HOME", "  ")]),
            true,
            |_: &Path| {
                probed.set(true);
                true
            },
        );
        assert!(!probed.get(), "a blank XDG_DATA_HOME is unset");
    }

    /// The same rule through the launch plan, against the real filesystem.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn omp_session_import_reads_an_existing_xdg_data_dir() {
        let home = tempfile::tempdir().unwrap();
        let xdg = tempfile::tempdir().unwrap();
        let mut env = vec![(
            "XDG_DATA_HOME".to_string(),
            xdg.path().to_string_lossy().into_owned(),
        )];
        // Blank masks whatever the developer's shell exports.
        for name in [
            "PI_CODING_AGENT_SESSION_DIR",
            "PI_CODING_AGENT_DIR",
            "PI_CONFIG_DIR",
            "OMP_PROFILE",
        ] {
            env.push((name.to_string(), String::new()));
        }
        let plan = || {
            build_launch_plan_with_env(
                ManagedHarness::Omp,
                None,
                Vec::new(),
                None,
                &env,
                Some(LaunchRoots {
                    home: home.path(),
                    cwd: home.path(),
                }),
            )
            .unwrap()
            .session_dir
        };
        assert_eq!(plan(), None, "no XDG omp dir yet: the default store");
        std::fs::create_dir(xdg.path().join("omp")).unwrap();
        assert_eq!(plan(), Some(xdg.path().join("omp").join("sessions")));
    }

    /// Blank relocation values are unset, the same rule the hook and MCP
    /// installers apply; otherwise import read `<cwd>/   /...` while auto-wire
    /// installed into the default home.
    #[test]
    fn native_store_environment_overrides_treat_blank_as_unset() {
        for blank in ["", "   ", "\t"] {
            for harness in [
                ManagedHarness::Claude,
                ManagedHarness::Codex,
                ManagedHarness::OpenCode,
                ManagedHarness::OpenCode2,
                ManagedHarness::Pi,
                ManagedHarness::Omp,
                ManagedHarness::Kimi,
                ManagedHarness::Kiro,
                ManagedHarness::KiroV3,
                ManagedHarness::Grok,
            ] {
                assert_eq!(
                    environment_session_dir_with(
                        harness,
                        Some(Path::new("/home/me")),
                        None,
                        |_| Some(OsString::from(blank))
                    ),
                    None,
                    "{harness:?} with {blank:?}"
                );
            }
        }
        assert_eq!(
            environment_session_dir_with(
                ManagedHarness::Pi,
                None,
                None,
                env_of(&[
                    ("PI_CODING_AGENT_SESSION_DIR", "   "),
                    ("PI_CODING_AGENT_DIR", "/stores/pi")
                ])
            ),
            Some(PathBuf::from("/stores/pi/sessions"))
        );
    }

    #[test]
    fn utility_subcommands_are_passed_through_without_resume_flags() {
        let plan = build_launch_plan(
            ManagedHarness::Codex,
            None,
            vec![OsString::from("doctor")],
            Some("linked"),
        )
        .unwrap();
        assert_eq!(plan.mode, LaunchMode::Passthrough);
        assert_eq!(strings(&plan.args), ["doctor"]);
    }

    #[test]
    fn kimi_fresh_launch_injects_no_session_selector() {
        // Kimi rejects caller-chosen ids for new sessions, so a fresh launch
        // must leave argv untouched even though the harness is managed.
        let plan = build_launch_plan(
            ManagedHarness::Kimi,
            None,
            vec![OsString::from("continue here")],
            None,
        )
        .unwrap();
        assert_eq!(strings(&plan.args), ["continue here"]);
        assert_eq!(plan.expected_session_id, None);
        assert_eq!(plan.mode, LaunchMode::Session);
    }

    #[test]
    fn kimi_cli_name_is_an_alias_for_kimi_code() {
        for name in ["kimi", "kimi-code", "kimi-cli"] {
            assert_eq!(ManagedHarness::from_name(name), Some(ManagedHarness::Kimi));
        }
    }

    #[test]
    fn kimi_resume_appends_session_selector_after_user_arguments() {
        let plan = build_launch_plan(
            ManagedHarness::Kimi,
            None,
            vec![OsString::from("--model"), OsString::from("k2")],
            Some("session_abc"),
        )
        .unwrap();
        assert_eq!(
            strings(&plan.args),
            ["--model", "k2", "--session", "session_abc"]
        );
        assert_eq!(plan.expected_session_id.as_deref(), Some("session_abc"));
    }

    #[test]
    fn kimi_explicit_selector_always_wins_including_bare_picker() {
        for native in [
            vec![
                OsString::from("--session"),
                OsString::from("session_chosen"),
            ],
            vec![OsString::from("--resume=session_chosen")],
            vec![OsString::from("-c")],
            // Bare `--session` opens the native picker; it is still an
            // explicit user choice, so nothing may be injected and no id is
            // known up front.
            vec![OsString::from("--session")],
        ] {
            let plan = build_launch_plan(
                ManagedHarness::Kimi,
                None,
                native.clone(),
                Some("session_linked"),
            )
            .unwrap();
            assert_eq!(plan.args, native, "{native:?} must stay byte-identical");
            assert_ne!(plan.expected_session_id.as_deref(), Some("session_linked"));
        }
        let chosen = build_launch_plan(
            ManagedHarness::Kimi,
            None,
            vec![
                OsString::from("--session"),
                OsString::from("session_chosen"),
            ],
            Some("session_linked"),
        )
        .unwrap();
        assert_eq!(
            chosen.expected_session_id.as_deref(),
            Some("session_chosen")
        );
    }

    #[test]
    fn kimi_utility_subcommands_are_passed_through() {
        for utility in ["export", "doctor", "provider", "upgrade", "server"] {
            let plan = build_launch_plan(
                ManagedHarness::Kimi,
                None,
                vec![OsString::from(utility)],
                Some("session_linked"),
            )
            .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{utility}");
            assert_eq!(strings(&plan.args), [utility]);
        }
    }

    #[test]
    fn kimi_noninteractive_prompt_blocks_adoption() {
        assert!(!allows_native_session_adoption(
            ManagedHarness::Kimi,
            &[OsString::from("-p"), OsString::from("summarize")]
        ));
        assert!(!allows_native_session_adoption(
            ManagedHarness::Kimi,
            &[OsString::from("--prompt"), OsString::from("summarize")]
        ));
        assert!(allows_native_session_adoption(
            ManagedHarness::Kimi,
            &[OsString::from("--model"), OsString::from("k2")]
        ));
    }

    #[test]
    fn kimi_yolo_respects_native_aliases_and_auto_conflict() {
        for already in ["--yolo", "-y", "--yes", "--auto-approve", "--auto"] {
            let mut args = vec![OsString::from(already)];
            apply_yolo(ManagedHarness::Kimi, &mut args);
            assert_eq!(strings(&args), [already], "{already} must not duplicate");
        }
    }

    #[test]
    fn grok_generates_then_resumes_native_session() {
        let fresh = build_launch_plan(ManagedHarness::Grok, None, vec![], None).unwrap();
        let id = fresh.expected_session_id.clone().unwrap();
        assert_eq!(strings(&fresh.args), ["--session-id", id.as_str()]);

        let resumed = build_launch_plan(
            ManagedHarness::Grok,
            None,
            vec![OsString::from("--model"), OsString::from("grok-4.5")],
            Some(&id),
        )
        .unwrap();
        assert_eq!(
            strings(&resumed.args),
            ["--model", "grok-4.5", "--resume", id.as_str()]
        );
    }

    #[test]
    fn grok_explicit_selector_always_wins_including_bare_picker_and_fork() {
        for native in [
            vec![OsString::from("--resume"), OsString::from("chosen")],
            vec![OsString::from("--session-id=chosen")],
            vec![OsString::from("-c")],
            vec![OsString::from("--fork-session")],
            // Bare `--resume` opens the native picker; still an explicit
            // choice, so nothing may be injected.
            vec![OsString::from("--resume")],
        ] {
            let plan =
                build_launch_plan(ManagedHarness::Grok, None, native.clone(), Some("linked"))
                    .unwrap();
            assert_eq!(plan.args, native, "{native:?} must stay byte-identical");
            assert_ne!(plan.expected_session_id.as_deref(), Some("linked"));
        }
    }

    #[test]
    fn a_fork_selector_never_expects_the_session_it_forks_from() {
        let parent = "11111111-1111-4111-8111-111111111111";
        let fork = "22222222-2222-4222-8222-222222222222";
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        for (harness, forked, resumed) in [
            (
                ManagedHarness::Claude,
                args(&["--resume", parent, "--fork-session"]),
                args(&["--resume", parent]),
            ),
            (
                ManagedHarness::OpenCode,
                args(&["--session", parent, "--fork"]),
                args(&["--session", parent]),
            ),
            (
                ManagedHarness::OpenCode2,
                args(&["-s", parent, "--fork"]),
                args(&["-s", parent]),
            ),
            (
                ManagedHarness::Grok,
                args(&["--resume", parent, "--fork-session"]),
                args(&["--resume", parent]),
            ),
            (
                ManagedHarness::CommandCode,
                args(&["--resume", parent, "--fork-session"]),
                args(&["--resume", parent]),
            ),
        ] {
            let plan = build_launch_plan(harness, None, forked.clone(), Some(parent)).unwrap();
            assert_eq!(plan.args, forked, "{harness:?}");
            assert_eq!(plan.expected_session_id, None, "{harness:?} fork");
            let plan = build_launch_plan(harness, None, resumed, Some(parent)).unwrap();
            assert_eq!(
                plan.expected_session_id.as_deref(),
                Some(parent),
                "{harness:?} resume"
            );
        }
        let plan = build_launch_plan(
            ManagedHarness::Claude,
            None,
            args(&["--resume", parent, "--fork-session", "--session-id", fork]),
            None,
        )
        .unwrap();
        assert_eq!(plan.expected_session_id.as_deref(), Some(fork));
        // Grok names a fork with `-s`/`--session-id` the same way; the parent
        // given to `-r` is never the expected id.
        for named in [
            args(&["-r", parent, "--fork-session", "-s", fork]),
            args(&["--continue", "--fork-session", "--session-id", fork]),
        ] {
            let plan = build_launch_plan(ManagedHarness::Grok, None, named, None).unwrap();
            assert_eq!(
                plan.expected_session_id.as_deref(),
                Some(fork),
                "Grok named fork"
            );
        }
    }

    #[test]
    fn grok_utility_subcommands_are_passed_through() {
        for utility in ["agent", "sessions", "login", "export", "doctor", "wrap"] {
            let plan = build_launch_plan(
                ManagedHarness::Grok,
                None,
                vec![OsString::from(utility)],
                Some("linked"),
            )
            .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{utility}");
            assert_eq!(strings(&plan.args), [utility]);
        }
    }

    #[test]
    fn grok_noninteractive_prompt_blocks_adoption() {
        for args in [
            vec![OsString::from("-p"), OsString::from("summarize")],
            vec![OsString::from("--single"), OsString::from("summarize")],
            vec![OsString::from("--prompt-file"), OsString::from("p.md")],
        ] {
            assert!(!allows_native_session_adoption(ManagedHarness::Grok, &args));
        }
        assert!(allows_native_session_adoption(
            ManagedHarness::Grok,
            &[OsString::from("--model"), OsString::from("grok-4.5")]
        ));
    }

    #[test]
    fn grok_yolo_respects_the_always_approve_alias() {
        for already in ["--yolo", "--always-approve"] {
            let mut args = vec![OsString::from(already)];
            apply_yolo(ManagedHarness::Grok, &mut args);
            assert_eq!(strings(&args), [already], "{already} must not duplicate");
        }
    }

    #[test]
    fn grok_build_name_is_an_alias_for_grok() {
        for name in ["grok", "grok-build"] {
            assert_eq!(ManagedHarness::from_name(name), Some(ManagedHarness::Grok));
        }
    }

    #[test]
    fn grok_home_environment_override_points_at_sessions_root() {
        let get = |name: &str| (name == "GROK_HOME").then(|| OsString::from("/stores/grok"));
        assert_eq!(
            environment_session_dir_with(ManagedHarness::Grok, None, None, get).as_deref(),
            Some(std::path::Path::new("/stores/grok/sessions"))
        );
    }

    #[test]
    fn copilot_generates_then_resumes_native_session_after_user_arguments() {
        let fresh = build_launch_plan(
            ManagedHarness::Copilot,
            None,
            vec![OsString::from("--model"), OsString::from("gpt-5.6")],
            None,
        )
        .unwrap();
        let id = fresh.expected_session_id.clone().unwrap();
        assert!(Uuid::parse_str(&id).is_ok());
        assert_eq!(
            strings(&fresh.args),
            ["--model", "gpt-5.6", "--session-id", id.as_str()]
        );
        assert_eq!(fresh.mode, LaunchMode::Session);

        let resumed = build_launch_plan(
            ManagedHarness::Copilot,
            None,
            vec![OsString::from("--model"), OsString::from("gpt-5.6")],
            Some(&id),
        )
        .unwrap();
        // The `=` form keeps the optional-value `--resume` from consuming a
        // following argument.
        let selector = format!("--resume={id}");
        assert_eq!(
            strings(&resumed.args),
            ["--model", "gpt-5.6", selector.as_str()]
        );
        assert_eq!(resumed.expected_session_id.as_deref(), Some(id.as_str()));
    }

    #[test]
    fn copilot_explicit_selector_always_wins_including_bare_picker() {
        let exact = "0cb916db-26aa-40f2-86b5-1ba81b225fd2";
        for (native, expected) in [
            (
                vec![OsString::from("--resume"), OsString::from(exact)],
                Some(exact),
            ),
            (
                vec![OsString::from(format!("--session-id={exact}"))],
                Some(exact),
            ),
            (vec![OsString::from(format!("-r={exact}"))], Some(exact)),
            // Names and id prefixes resolve natively; they identify nothing
            // before launch.
            (vec![OsString::from("--resume=my feature")], None),
            (vec![OsString::from("--resume=0cb916d")], None),
            (vec![OsString::from("--continue")], None),
            (vec![OsString::from("--connect")], None),
            // A bare `--resume` opens the native picker; still an explicit
            // choice, so nothing may be injected.
            (vec![OsString::from("--resume")], None),
        ] {
            let plan = build_launch_plan(
                ManagedHarness::Copilot,
                None,
                native.clone(),
                Some("linked"),
            )
            .unwrap();
            assert_eq!(plan.args, native, "{native:?} must stay byte-identical");
            assert_eq!(plan.expected_session_id.as_deref(), expected, "{native:?}");
            assert!(!allows_native_session_adoption(
                ManagedHarness::Copilot,
                &native
            ));
        }
    }

    #[test]
    fn copilot_utility_subcommands_are_passed_through() {
        for utility in [
            "login", "sessions", "mcp", "plugin", "update", "version", "help", "config", "init",
        ] {
            let plan = build_launch_plan(
                ManagedHarness::Copilot,
                None,
                vec![OsString::from(utility)],
                Some("linked"),
            )
            .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{utility}");
            assert_eq!(strings(&plan.args), [utility]);
        }
        for flag in ["--help", "-h", "--version", "-v"] {
            let plan = build_launch_plan(
                ManagedHarness::Copilot,
                None,
                vec![OsString::from(flag)],
                None,
            )
            .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{flag}");
            assert_eq!(strings(&plan.args), [flag]);
        }
    }

    #[test]
    fn copilot_prompt_blocks_adoption_but_interactive_seed_does_not() {
        for args in [
            vec![OsString::from("-p"), OsString::from("summarize")],
            vec![OsString::from("--prompt=summarize")],
        ] {
            assert!(!allows_native_session_adoption(
                ManagedHarness::Copilot,
                &args
            ));
            // A one-shot prompt still records a native session.
            let plan = build_launch_plan(ManagedHarness::Copilot, None, args, None).unwrap();
            assert_eq!(plan.mode, LaunchMode::Session);
        }
        assert!(allows_native_session_adoption(
            ManagedHarness::Copilot,
            &[OsString::from("-i"), OsString::from("summarize")]
        ));
    }

    #[test]
    fn copilot_yolo_respects_the_allow_all_alias() {
        for already in ["--yolo", "--allow-all"] {
            let mut args = vec![OsString::from(already)];
            apply_yolo(ManagedHarness::Copilot, &mut args);
            assert_eq!(strings(&args), [already], "{already} must not duplicate");
        }
        // Narrower grants are additive in Copilot; the wrapper's request
        // still has to widen them explicitly.
        let mut args = vec![OsString::from("--allow-all-tools")];
        apply_yolo(ManagedHarness::Copilot, &mut args);
        assert_eq!(strings(&args), ["--allow-all-tools", "--yolo"]);
    }

    #[test]
    fn copilot_names_parse_to_one_variant() {
        for name in ["copilot", "copilot-cli"] {
            assert_eq!(
                ManagedHarness::from_name(name),
                Some(ManagedHarness::Copilot)
            );
        }
        assert_eq!(ManagedHarness::Copilot.agent_kind(), AgentKind::CopilotCli);
        assert_eq!(ManagedHarness::Copilot.executable(), "copilot");
        assert!(!ManagedHarness::Copilot.lacks_session_end_hook());
    }

    #[test]
    fn copilot_home_environment_override_points_at_session_state() {
        let get = |name: &str| (name == "COPILOT_HOME").then(|| OsString::from("/stores/copilot"));
        assert_eq!(
            environment_session_dir_with(ManagedHarness::Copilot, None, None, get).as_deref(),
            Some(std::path::Path::new("/stores/copilot/session-state"))
        );
        assert_eq!(
            store_override_vars(ManagedHarness::Copilot),
            ["COPILOT_HOME"]
        );
    }

    #[test]
    fn kimi_home_environment_override_points_at_sessions_root() {
        let get =
            |name: &str| (name == "KIMI_CODE_HOME").then(|| OsString::from("/stores/kimi-code"));
        assert_eq!(
            environment_session_dir_with(ManagedHarness::Kimi, None, None, get).as_deref(),
            Some(std::path::Path::new("/stores/kimi-code/sessions"))
        );
    }

    #[test]
    fn kiro_names_parse_to_the_v2_adapter() {
        for name in ["kiro", "kiro-cli"] {
            assert_eq!(ManagedHarness::from_name(name), Some(ManagedHarness::Kiro));
        }
        assert_eq!(ManagedHarness::Kiro.executable(), "kiro-cli");
    }

    #[test]
    fn kiro_fresh_and_linked_launches_preserve_native_arguments() {
        let fresh = build_launch_plan(
            ManagedHarness::Kiro,
            None,
            vec![OsString::from("--model"), OsString::from("sonnet")],
            None,
        )
        .unwrap();
        assert_eq!(strings(&fresh.args), ["--model", "sonnet"]);
        assert_eq!(fresh.expected_session_id, None);

        let linked = build_launch_plan(
            ManagedHarness::Kiro,
            None,
            vec![OsString::from("--model"), OsString::from("sonnet")],
            Some("3f6d1c2a-0000-4000-8000-000000000aaa"),
        )
        .unwrap();
        assert_eq!(
            strings(&linked.args),
            [
                "--model",
                "sonnet",
                "--resume-id",
                "3f6d1c2a-0000-4000-8000-000000000aaa"
            ]
        );

        let explicit = build_launch_plan(
            ManagedHarness::KiroV3,
            None,
            vec![
                OsString::from("--resume-id"),
                OsString::from("sess_5f8f43ff-d4b0-4b46-9320-f2f756ced54b"),
            ],
            Some("sess_c3774f9d-269e-40d1-aa02-2bb0c0817b4e"),
        )
        .unwrap();
        assert_eq!(
            strings(&explicit.args),
            [
                "--v3",
                "--resume-id",
                "sess_5f8f43ff-d4b0-4b46-9320-f2f756ced54b"
            ]
        );
    }

    #[test]
    fn kiro_v3_fresh_and_linked_launches_select_only_the_v3_store() {
        let fresh = build_launch_plan(
            ManagedHarness::KiroV3,
            None,
            vec![OsString::from("--model"), OsString::from("sonnet")],
            None,
        )
        .unwrap();
        assert_eq!(strings(&fresh.args), ["--v3", "--model", "sonnet"]);
        assert_eq!(fresh.expected_session_id, None);

        let linked = build_launch_plan(
            ManagedHarness::KiroV3,
            None,
            vec![OsString::from("--v3"), OsString::from("--mode=vibe")],
            Some("sess_c3774f9d-269e-40d1-aa02-2bb0c0817b4e"),
        )
        .unwrap();
        assert_eq!(
            strings(&linked.args),
            [
                "--v3",
                "--mode=vibe",
                "--resume-id",
                "sess_c3774f9d-269e-40d1-aa02-2bb0c0817b4e"
            ]
        );
    }

    #[test]
    fn kiro_engine_selection_distinguishes_v2_v3_and_unknown_values() {
        assert!(kiro_selects_v3_engine(&[OsString::from("--v3")]));
        assert!(kiro_selects_v3_engine(&[OsString::from("--mode=vibe")]));
        assert!(kiro_selects_v3_engine(&[
            OsString::from("--agent-engine"),
            OsString::from("v3")
        ]));
        assert!(kiro_selects_v2_engine(&[OsString::from(
            "--agent-engine=v2"
        )]));
        assert!(!kiro_selects_v3_engine(&[OsString::from(
            "--agent-engine=future"
        )]));
        assert!(kiro_selects_non_default_engine(&[OsString::from(
            "--agent-engine=future"
        )]));
    }

    #[test]
    fn kiro_explicit_selectors_and_non_v2_engines_are_never_overridden() {
        for native in [
            vec![OsString::from("--resume")],
            vec![
                OsString::from("--resume-id"),
                OsString::from("3f6d1c2a-0000-4000-8000-000000000aaa"),
            ],
            vec![OsString::from("--resume-picker")],
            vec![OsString::from("--v3")],
            vec![OsString::from("--agent-engine"), OsString::from("v1")],
        ] {
            let plan = build_launch_plan(
                ManagedHarness::Kiro,
                None,
                native.clone(),
                Some("3f6d1c2a-0000-4000-8000-000000000bbb"),
            )
            .unwrap();
            assert_eq!(plan.args, native, "{native:?} must stay byte-identical");
        }
    }

    #[test]
    fn kiro_utilities_are_passthrough_even_after_global_flags() {
        for native in [
            vec![OsString::from("login")],
            vec![OsString::from("-vv"), OsString::from("doctor")],
            vec![
                OsString::from("--agent"),
                OsString::from("reviewer"),
                OsString::from("mcp"),
            ],
        ] {
            let plan = build_launch_plan(
                ManagedHarness::Kiro,
                None,
                native.clone(),
                Some("3f6d1c2a-0000-4000-8000-000000000aaa"),
            )
            .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{native:?}");
            assert_eq!(plan.args, native);
        }
        assert_eq!(
            build_launch_plan(
                ManagedHarness::Kiro,
                None,
                vec![OsString::from("chat")],
                None,
            )
            .unwrap()
            .mode,
            LaunchMode::Session
        );
    }

    fn kiro_yolo(harness: ManagedHarness, native: &[&str]) -> Vec<String> {
        let mut args: Vec<OsString> = native.iter().map(OsString::from).collect();
        apply_yolo(harness, &mut args);
        strings(&args)
    }

    #[test]
    fn kiro_yolo_places_trust_all_tools_right_after_chat_on_both_engines() {
        for harness in [ManagedHarness::Kiro, ManagedHarness::KiroV3] {
            assert_eq!(kiro_yolo(harness, &[]), ["chat", "--trust-all-tools"]);
            assert_eq!(
                kiro_yolo(harness, &["--v3"]),
                ["chat", "--trust-all-tools", "--v3"]
            );
            assert_eq!(
                kiro_yolo(harness, &["chat", "hi"]),
                ["chat", "--trust-all-tools", "hi"]
            );
            assert_eq!(
                kiro_yolo(harness, &["-v", "chat", "--no-interactive", "hi"]),
                ["-v", "chat", "--trust-all-tools", "--no-interactive", "hi"]
            );
            // An agent named `chat` is the value of `--agent`, not the subcommand.
            assert_eq!(
                kiro_yolo(harness, &["--agent", "chat"]),
                ["chat", "--trust-all-tools", "--agent", "chat"]
            );
            assert_eq!(
                kiro_yolo(harness, &["--resume-id=abc", "chat"]),
                ["--resume-id=abc", "chat", "--trust-all-tools"]
            );
            // The root's value-taking flags: their values are never the subcommand.
            assert_eq!(
                kiro_yolo(harness, &["--cloud", "--repo", "owner/name"]),
                [
                    "chat",
                    "--trust-all-tools",
                    "--cloud",
                    "--repo",
                    "owner/name"
                ]
            );
            assert_eq!(
                kiro_yolo(harness, &["--repo=owner/name", "chat"]),
                ["--repo=owner/name", "chat", "--trust-all-tools"]
            );
        }
        assert_eq!(
            kiro_yolo(ManagedHarness::Kiro, &["chat", "--agent-engine", "v2"]),
            ["chat", "--trust-all-tools", "--agent-engine", "v2"]
        );
    }

    #[test]
    fn kiro_yolo_never_widens_a_native_trust_choice_and_is_idempotent() {
        for already in ["--trust-all-tools", "-a", "--trust-tools=fs_read"] {
            for harness in [ManagedHarness::Kiro, ManagedHarness::KiroV3] {
                assert_eq!(kiro_yolo(harness, &["chat", already]), ["chat", already]);
            }
        }
        let mut args = Vec::new();
        apply_yolo(ManagedHarness::KiroV3, &mut args);
        apply_yolo(ManagedHarness::KiroV3, &mut args);
        assert_eq!(strings(&args), ["chat", "--trust-all-tools"]);
    }

    #[test]
    fn kiro_yolo_leaves_other_subcommands_and_unmodeled_engines_alone() {
        for native in [
            &["login"][..],
            &["--agent", "reviewer", "mcp"],
            &["-vv", "doctor"],
            &["--version"],
            &["-V"],
            &["--help-all"],
            &["chat", "--help"],
        ] {
            assert_eq!(kiro_yolo(ManagedHarness::Kiro, native), native);
        }
        let v1 = ["chat", "--agent-engine", "v1"].map(OsString::from);
        let v3_plan = build_launch_plan(ManagedHarness::KiroV3, None, v1.to_vec(), None).unwrap();
        assert_eq!(strings(&v3_plan.args)[0], "--v3");
        assert!(kiro_yolo_engine_is_unverified(
            ManagedHarness::KiroV3,
            &v3_plan.args
        ));
        let mut args = v3_plan.args.clone();
        apply_yolo(ManagedHarness::KiroV3, &mut args);
        assert_eq!(args, v3_plan.args);
        for harness in [ManagedHarness::Kiro, ManagedHarness::KiroV3] {
            assert!(kiro_yolo_engine_is_unverified(harness, &v1), "{harness:?}");
            assert_eq!(
                kiro_yolo(harness, &["chat", "--agent-engine", "v1"]),
                ["chat", "--agent-engine", "v1"],
                "{harness:?}"
            );
        }
        for verified in [
            &["--v3"][..],
            &["--mode", "vibe"],
            &["--agent-engine", "v2"],
            &[],
        ] {
            let args: Vec<OsString> = verified.iter().map(OsString::from).collect();
            assert!(
                !kiro_yolo_engine_is_unverified(ManagedHarness::Kiro, &args),
                "{verified:?}"
            );
            assert!(
                !kiro_yolo_engine_is_unverified(ManagedHarness::KiroV3, &args),
                "{verified:?}"
            );
        }
    }

    #[test]
    fn kiro_yolo_on_a_managed_v3_resume_keeps_the_planned_selectors() {
        let mut plan = build_launch_plan(
            ManagedHarness::KiroV3,
            None,
            Vec::new(),
            Some("sess_3f6d1c2a-0000-4000-8000-000000000aaa"),
        )
        .unwrap();
        apply_yolo(ManagedHarness::KiroV3, &mut plan.args);
        assert_eq!(
            strings(&plan.args),
            [
                "chat",
                "--trust-all-tools",
                "--v3",
                "--resume-id",
                "sess_3f6d1c2a-0000-4000-8000-000000000aaa"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn kiro_yolo_treats_a_non_utf8_root_argument_as_the_subcommand() {
        use std::os::unix::ffi::OsStringExt as _;
        let bad = OsString::from_vec(vec![0xff]);
        let mut args = vec![OsString::from("-v"), bad.clone()];
        apply_yolo(ManagedHarness::Kiro, &mut args);
        assert_eq!(args, [OsString::from("-v"), bad]);
    }

    #[test]
    fn kiro_noninteractive_and_one_shot_modes_are_passthrough() {
        for native in [
            vec![OsString::from("--no-interactive"), OsString::from("hi")],
            vec![OsString::from("--list-sessions")],
            vec![OsString::from("--list-models")],
            vec![
                OsString::from("--delete-session"),
                OsString::from("3f6d1c2a-0000-4000-8000-000000000aaa"),
            ],
        ] {
            assert_eq!(
                build_launch_plan(ManagedHarness::Kiro, None, native, None)
                    .unwrap()
                    .mode,
                LaunchMode::Passthrough
            );
        }
    }

    #[test]
    fn kiro_home_override_points_at_the_cli_session_store() {
        let get = |name: &str| (name == "KIRO_HOME").then(|| OsString::from("/stores/kiro"));
        assert_eq!(
            environment_session_dir_with(ManagedHarness::Kiro, None, None, get).as_deref(),
            Some(std::path::Path::new("/stores/kiro/sessions/cli"))
        );
        let get = |name: &str| (name == "KIRO_HOME").then(|| OsString::from("/stores/kiro"));
        assert_eq!(
            environment_session_dir_with(ManagedHarness::KiroV3, None, None, get).as_deref(),
            Some(std::path::Path::new("/stores/kiro/sessions"))
        );
    }

    #[test]
    fn antigravity_names_parse_to_one_variant() {
        for name in ["antigravity", "antigravity-cli", "agy"] {
            assert_eq!(
                ManagedHarness::from_name(name),
                Some(ManagedHarness::Antigravity)
            );
        }
        assert_eq!(ManagedHarness::Antigravity.executable(), "agy");
    }

    /// `agy` rejects a caller-chosen id for a new conversation, so a fresh
    /// launch must leave argv untouched even though the harness is managed.
    #[test]
    fn antigravity_fresh_launch_injects_no_selector() {
        let plan = build_launch_plan(
            ManagedHarness::Antigravity,
            None,
            vec![OsString::from("--model"), OsString::from("gemini-3-pro")],
            None,
        )
        .unwrap();
        assert_eq!(strings(&plan.args), ["--model", "gemini-3-pro"]);
        assert_eq!(plan.expected_session_id, None);
        assert_eq!(plan.mode, LaunchMode::Session);
    }

    #[test]
    fn antigravity_resume_appends_conversation_selector_after_user_arguments() {
        let plan = build_launch_plan(
            ManagedHarness::Antigravity,
            None,
            vec![OsString::from("--effort"), OsString::from("high")],
            Some("a0d5ac62-2501-4780-b783-76d159c56cb3"),
        )
        .unwrap();
        assert_eq!(
            strings(&plan.args),
            [
                "--effort",
                "high",
                "--conversation",
                "a0d5ac62-2501-4780-b783-76d159c56cb3"
            ]
        );
        assert_eq!(
            plan.expected_session_id.as_deref(),
            Some("a0d5ac62-2501-4780-b783-76d159c56cb3")
        );
    }

    #[test]
    fn antigravity_explicit_selector_always_wins() {
        for (native, expected_id) in [
            (
                vec![OsString::from("--conversation"), OsString::from("chosen")],
                Some("chosen"),
            ),
            (
                vec![OsString::from("--conversation=chosen")],
                Some("chosen"),
            ),
            (
                vec![OsString::from("--resume"), OsString::from("chosen")],
                Some("chosen"),
            ),
            (vec![OsString::from("--resume=chosen")], Some("chosen")),
            (
                vec![OsString::from("-r"), OsString::from("chosen")],
                Some("chosen"),
            ),
            (vec![OsString::from("-r=chosen")], Some("chosen")),
            // `--continue` names no conversation but is still the user's
            // explicit choice, so nothing may be injected over it.
            (vec![OsString::from("--continue")], None),
            (vec![OsString::from("-c")], None),
        ] {
            let plan = build_launch_plan(
                ManagedHarness::Antigravity,
                None,
                native.clone(),
                Some("linked"),
            )
            .unwrap();
            assert_eq!(plan.args, native, "{native:?} must stay byte-identical");
            assert_eq!(plan.expected_session_id.as_deref(), expected_id);
        }
    }

    #[test]
    fn antigravity_utility_subcommands_are_passed_through() {
        for utility in [
            "acp",
            "agent",
            "agents",
            "changelog",
            "conversations",
            "help",
            "install",
            "login",
            "logout",
            "mcp",
            "mic-serve",
            "models",
            "plugin",
            "plugins",
            "remote-control",
            "update",
            "usage",
        ] {
            let plan = build_launch_plan(
                ManagedHarness::Antigravity,
                None,
                vec![OsString::from(utility)],
                Some("linked"),
            )
            .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{utility}");
            assert_eq!(strings(&plan.args), [utility]);
        }
    }

    #[test]
    fn antigravity_continue_rewrites_only_eligible_local_continue_flags() {
        let id = "007ff45c-fd6e-43de-8ce0-72978ee1aaa9";
        for (input, expected) in [
            (vec!["--continue"], vec!["--conversation", id]),
            (
                vec!["-c", "--effort", "high"],
                vec!["--conversation", id, "--effort", "high"],
            ),
            (
                vec!["--continue=false", "-c=true", "--", "-c"],
                vec!["--conversation", id, "--", "-c"],
            ),
        ] {
            let native: Vec<OsString> = input.iter().map(OsString::from).collect();
            assert!(
                antigravity_requests_continue(ManagedHarness::Antigravity, &native),
                "{input:?}"
            );
            let mut plan =
                build_launch_plan(ManagedHarness::Antigravity, None, native, Some("linked"))
                    .unwrap();
            assert!(rewrite_antigravity_continue(&mut plan, id).unwrap());
            assert_eq!(strings(&plan.args), expected, "{input:?}");
            assert_eq!(plan.expected_session_id.as_deref(), Some(id));
        }

        for ineligible in [
            vec!["--continue=false"],
            vec!["-c", "--continue=false"],
            vec!["-i", "--continue"],
            vec!["--prompt", "-c"],
            vec!["--", "--continue"],
            vec!["--continue", "--remote-agent"],
            vec!["--continue", "--new-project"],
            vec!["--continue", "--conversation", "chosen"],
            vec!["--continue", "-r=chosen"],
            vec!["conversations", "list", "--continue"],
        ] {
            let native: Vec<OsString> = ineligible.iter().map(OsString::from).collect();
            assert!(
                !antigravity_requests_continue(ManagedHarness::Antigravity, &native),
                "{ineligible:?} must not trigger local continue rewrite"
            );
            let mut plan =
                build_launch_plan(ManagedHarness::Antigravity, None, native.clone(), None).unwrap();
            assert!(!rewrite_antigravity_continue(&mut plan, id).unwrap());
            assert_eq!(plan.args, native);
        }

        let mut plan = build_launch_plan(
            ManagedHarness::Antigravity,
            None,
            vec![OsString::from("--continue")],
            None,
        )
        .unwrap();
        assert!(rewrite_antigravity_continue(&mut plan, "sk-abcdefghijklmnopqrstuvwx").is_err());
    }

    /// `--print` and its `--prompt` alias answer and exit; `-i`
    /// (`--prompt-interactive`) seeds a prompt and keeps the session open, so
    /// it must stay adoptable.
    #[test]
    fn antigravity_print_blocks_adoption_but_interactive_prompt_does_not() {
        for blocked in [
            vec![OsString::from("-p"), OsString::from("summarize")],
            vec![OsString::from("--print"), OsString::from("summarize")],
            vec![OsString::from("--prompt"), OsString::from("summarize")],
        ] {
            assert!(!allows_native_session_adoption(
                ManagedHarness::Antigravity,
                &blocked
            ));
        }
        assert!(allows_native_session_adoption(
            ManagedHarness::Antigravity,
            &[OsString::from("-i"), OsString::from("start here")]
        ));
    }

    #[test]
    fn transcript_capability_marks_only_antigravity_spool_only() {
        for harness in [
            ManagedHarness::Claude,
            ManagedHarness::Codex,
            ManagedHarness::OpenCode,
            ManagedHarness::OpenCode2,
            ManagedHarness::Pi,
            ManagedHarness::Crush,
            ManagedHarness::Omp,
            ManagedHarness::Kimi,
            ManagedHarness::CommandCode,
            ManagedHarness::Kiro,
            ManagedHarness::KiroV3,
            ManagedHarness::Grok,
            ManagedHarness::Antigravity,
        ] {
            assert_eq!(
                harness.transcript_capability(),
                if harness == ManagedHarness::Antigravity {
                    TranscriptCapability::SpoolOnly
                } else {
                    TranscriptCapability::Export
                },
                "{}",
                harness.as_str()
            );
        }
    }

    #[test]
    fn only_harnesses_without_a_session_end_hook_need_finalizing() {
        let hookless = [
            ManagedHarness::CommandCode,
            ManagedHarness::Kiro,
            ManagedHarness::KiroV3,
            ManagedHarness::Antigravity,
        ];
        for harness in [
            ManagedHarness::Claude,
            ManagedHarness::Codex,
            ManagedHarness::OpenCode,
            ManagedHarness::OpenCode2,
            ManagedHarness::Pi,
            ManagedHarness::Crush,
            ManagedHarness::Omp,
            ManagedHarness::Kimi,
            ManagedHarness::Grok,
            ManagedHarness::Copilot,
            ManagedHarness::Gemini,
            ManagedHarness::Qwen,
        ]
        .into_iter()
        .chain(hookless)
        {
            assert_eq!(
                harness.lacks_session_end_hook(),
                hookless.contains(&harness),
                "{}",
                harness.as_str()
            );
        }
    }

    #[test]
    fn native_identity_selector_rejects_original_before_resume_arguments() {
        let bad = "sk-abcdefghijklmnopqrstuvwx";
        for (args, linked) in [
            (vec![OsString::from("resume"), OsString::from(bad)], None),
            (Vec::new(), Some(bad)),
        ] {
            let result = build_launch_plan(ManagedHarness::Codex, None, args, linked);
            assert!(
                result.is_err(),
                "selector must refuse dirty original identity"
            );
            assert!(!format!("{:#}", result.unwrap_err()).contains(bad));
        }
        let command_code = build_launch_plan(
            ManagedHarness::CommandCode,
            None,
            vec![OsString::from("--session"), OsString::from(bad)],
            None,
        );
        assert!(
            command_code.is_err(),
            "Command Code must check original privacy before UUID filtering"
        );
        let uuid = "11111111-1111-4111-8111-111111111111";
        let command_code = build_launch_plan(
            ManagedHarness::CommandCode,
            None,
            vec![OsString::from("--session"), OsString::from(uuid)],
            None,
        )
        .unwrap();
        assert_eq!(command_code.expected_session_id.as_deref(), Some(uuid));
        let command_code = build_launch_plan(
            ManagedHarness::CommandCode,
            None,
            vec![OsString::from("--session"), OsString::from("vendor-id")],
            None,
        )
        .unwrap();
        assert!(command_code.expected_session_id.is_none());
        assert!(command_code.args.iter().any(|arg| arg == "vendor-id"));
        let plan = build_launch_plan(
            ManagedHarness::Codex,
            None,
            Vec::new(),
            Some("vendor-界-01"),
        )
        .unwrap();
        assert_eq!(plan.expected_session_id.as_deref(), Some("vendor-界-01"));
        assert!(plan.args.iter().any(|arg| arg == "vendor-界-01"));
    }

    #[test]
    fn gemini_fresh_and_linked_resume_inject_native_selectors() {
        let fresh = build_launch_plan(
            ManagedHarness::Gemini,
            None,
            vec![OsString::from("--model"), OsString::from("gemini-2.5-pro")],
            None,
        )
        .unwrap();
        assert_eq!(fresh.mode, LaunchMode::Session);
        let generated = fresh.expected_session_id.as_deref().unwrap();
        assert!(Uuid::parse_str(generated).is_ok());
        assert_eq!(
            strings(&fresh.args),
            ["--model", "gemini-2.5-pro", "--session-id", generated]
        );

        let linked = "4c1ea47e-b134-4efe-a3d1-217a5d5c4e5d";
        let resumed = build_launch_plan(
            ManagedHarness::Gemini,
            None,
            vec![OsString::from("--model"), OsString::from("gemini-2.5-pro")],
            Some(linked),
        )
        .unwrap();
        assert_eq!(resumed.mode, LaunchMode::Session);
        assert_eq!(resumed.expected_session_id.as_deref(), Some(linked));
        assert_eq!(
            strings(&resumed.args),
            ["--model", "gemini-2.5-pro", "--resume", linked]
        );
    }

    #[test]
    fn gemini_explicit_selectors_always_win_over_linked_session() {
        let exact = "4c1ea47e-b134-4efe-a3d1-217a5d5c4e5d";
        for (native, expected) in [
            (
                vec![OsString::from("--resume"), OsString::from(exact)],
                Some(exact),
            ),
            (
                vec![OsString::from("-r"), OsString::from(exact)],
                Some(exact),
            ),
            (
                vec![OsString::from("--session-id"), OsString::from(exact)],
                Some(exact),
            ),
            (
                vec![OsString::from(format!("--session-id={exact}"))],
                Some(exact),
            ),
            // Index and "latest" resolve natively; they identify no UUID before launch.
            (
                vec![OsString::from("--resume"), OsString::from("latest")],
                None,
            ),
            (vec![OsString::from("--resume"), OsString::from("5")], None),
            (
                vec![
                    OsString::from("--session-file"),
                    OsString::from("/tmp/session.json"),
                ],
                None,
            ),
        ] {
            let plan = build_launch_plan(
                ManagedHarness::Gemini,
                None,
                native.clone(),
                Some("linked-id"),
            )
            .unwrap();
            assert_eq!(plan.args, native, "{native:?} must stay byte-identical");
            assert_eq!(plan.expected_session_id.as_deref(), expected, "{native:?}");
            assert!(!allows_native_session_adoption(
                ManagedHarness::Gemini,
                &native
            ));
        }
    }

    #[test]
    fn gemini_utility_subcommands_and_flags_are_passed_through() {
        for utility in [
            "mcp",
            "extensions",
            "extension",
            "skills",
            "skill",
            "hooks",
            "hook",
            "gemma",
        ] {
            let plan = build_launch_plan(
                ManagedHarness::Gemini,
                None,
                vec![OsString::from(utility)],
                Some("linked"),
            )
            .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{utility}");
            assert_eq!(strings(&plan.args), [utility]);
        }
        for flag in [
            "--help",
            "-h",
            "--version",
            "-v",
            "--list-sessions",
            "--delete-session",
            "--list-extensions",
            "-l",
        ] {
            let plan = build_launch_plan(
                ManagedHarness::Gemini,
                None,
                vec![OsString::from(flag)],
                None,
            )
            .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{flag}");
            assert_eq!(strings(&plan.args), [flag]);
        }
    }

    #[test]
    fn gemini_prompt_blocks_adoption_but_interactive_seed_does_not() {
        for args in [
            vec![OsString::from("-p"), OsString::from("summarize")],
            vec![OsString::from("--prompt=summarize")],
        ] {
            assert!(!allows_native_session_adoption(
                ManagedHarness::Gemini,
                &args
            ));
            let plan = build_launch_plan(ManagedHarness::Gemini, None, args, None).unwrap();
            assert_eq!(plan.mode, LaunchMode::Session);
        }
        assert!(allows_native_session_adoption(
            ManagedHarness::Gemini,
            &[OsString::from("-i"), OsString::from("summarize")]
        ));
    }

    #[test]
    fn gemini_debug_options_keep_utility_launches_in_passthrough() {
        let linked = "4c1ea47e-b134-4efe-a3d1-217a5d5c4e5d";
        for debug in [
            &["--debug"][..],
            &["-d"],
            &["--no-debug"],
            &["--debug", "false"],
            &["--debug=true"],
        ] {
            let args: Vec<_> = debug
                .iter()
                .copied()
                .chain(["mcp", "list"])
                .map(OsString::from)
                .collect();
            let plan = build_launch_plan(ManagedHarness::Gemini, None, args.clone(), Some(linked))
                .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{args:?}");
            assert_eq!(plan.args, args);
        }

        let args = ["--debug", "--prompt", "mcp"];
        let plan = build_launch_plan(
            ManagedHarness::Gemini,
            None,
            args.into_iter().map(OsString::from).collect(),
            Some(linked),
        )
        .unwrap();
        assert_eq!(plan.mode, LaunchMode::Session);
        assert_eq!(
            strings(&plan.args),
            ["--debug", "--prompt", "mcp", "--resume", linked]
        );
    }

    #[test]
    fn gemini_yolo_avoids_duplicating_short_flag_or_approval_mode() {
        let mut plain = vec![OsString::from("--model"), OsString::from("gemini-2.5-pro")];
        apply_yolo(ManagedHarness::Gemini, &mut plain);
        assert_eq!(strings(&plain), ["--model", "gemini-2.5-pro", "--yolo"]);

        for already in [
            vec!["--yolo"],
            vec!["-y"],
            vec!["--approval-mode", "auto_edit"],
            vec!["--approval-mode=yolo"],
        ] {
            let mut args: Vec<OsString> = already.iter().map(OsString::from).collect();
            apply_yolo(ManagedHarness::Gemini, &mut args);
            assert_eq!(strings(&args), already, "{already:?} must not duplicate");
        }
    }

    #[test]
    fn gemini_names_and_home_override_are_wired() {
        for name in ["gemini", "gemini-cli"] {
            assert_eq!(
                ManagedHarness::from_name(name),
                Some(ManagedHarness::Gemini)
            );
        }
        assert_eq!(ManagedHarness::Gemini.agent_kind(), AgentKind::GeminiCli);
        assert_eq!(ManagedHarness::Gemini.executable(), "gemini");
        assert_eq!(ManagedHarness::Gemini.as_str(), "gemini");
        assert!(!ManagedHarness::Gemini.lacks_session_end_hook());
        assert_eq!(
            store_override_vars(ManagedHarness::Gemini),
            ["GEMINI_CLI_HOME"]
        );
        let get = |name: &str| (name == "GEMINI_CLI_HOME").then(|| OsString::from("/stores/g"));
        assert_eq!(
            environment_session_dir_with(ManagedHarness::Gemini, None, None, get).as_deref(),
            Some(std::path::Path::new("/stores/g/.gemini/tmp"))
        );
    }

    fn qwen_args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn qwen_fresh_and_linked_resume_inject_native_selectors() {
        let fresh = build_launch_plan(
            ManagedHarness::Qwen,
            None,
            qwen_args(&["-m", "qwen3"]),
            None,
        )
        .unwrap();
        assert_eq!(fresh.mode, LaunchMode::Session);
        let generated = fresh.expected_session_id.as_deref().unwrap();
        assert!(Uuid::parse_str(generated).is_ok());
        assert_eq!(
            strings(&fresh.args),
            ["-m", "qwen3", "--session-id", generated]
        );

        let linked = "129fb520-b2ec-4e15-abf0-5f066da4c94b";
        let resumed = build_launch_plan(
            ManagedHarness::Qwen,
            None,
            qwen_args(&["-m", "qwen3"]),
            Some(linked),
        )
        .unwrap();
        assert_eq!(resumed.mode, LaunchMode::Session);
        assert_eq!(resumed.expected_session_id.as_deref(), Some(linked));
        assert_eq!(strings(&resumed.args), ["-m", "qwen3", "--resume", linked]);
    }

    #[test]
    fn qwen_explicit_selectors_always_win_over_linked_session() {
        let exact = "129fb520-b2ec-4e15-abf0-5f066da4c94b";
        let resume_eq = format!("--resume={exact}");
        for (native, expected) in [
            (vec!["--resume", exact], Some(exact)),
            (vec!["-r", exact], Some(exact)),
            (vec![resume_eq.as_str()], Some(exact)),
            (vec!["--session-id", exact], Some(exact)),
            // A bare `--resume` opens the picker; `--continue` names no id.
            (vec!["--resume"], None),
            (vec!["--continue"], None),
            (vec!["-c"], None),
            // A fork writes a new session, so the resumed id is not the one
            // the run produces.
            (vec!["--resume", exact, "--fork-session"], None),
            (vec!["-c", "--fork-session"], None),
        ] {
            let native = qwen_args(&native);
            let plan = build_launch_plan(
                ManagedHarness::Qwen,
                None,
                native.clone(),
                Some("linked-id"),
            )
            .unwrap();
            assert_eq!(plan.args, native, "{native:?} must stay byte-identical");
            assert_eq!(plan.expected_session_id.as_deref(), expected, "{native:?}");
            assert!(!allows_native_session_adoption(
                ManagedHarness::Qwen,
                &native
            ));
        }
    }

    #[test]
    fn qwen_utility_commands_and_flags_are_passed_through() {
        for utility in QWEN_ROOT_COMMANDS {
            for args in [
                vec![*utility, "list"],
                vec!["--debug", utility],
                vec!["-d", "true", utility],
            ] {
                let native = qwen_args(&args);
                let plan =
                    build_launch_plan(ManagedHarness::Qwen, None, native.clone(), Some("linked"))
                        .unwrap();
                assert_eq!(plan.mode, LaunchMode::Passthrough, "{args:?}");
                assert_eq!(plan.args, native);
            }
        }
        for args in [
            &["--help"][..],
            &["-h"],
            &["--version"],
            &["-v"],
            &["--list-extensions"],
            &["-l"],
            &["--acp"],
            &["--worktree"],
            &["--worktree", "feature"],
            &["--worktree=#12"],
            &["--chat-recording", "false"],
            &["--chat-recording=false"],
            &["--no-chat-recording"],
        ] {
            let plan =
                build_launch_plan(ManagedHarness::Qwen, None, qwen_args(args), None).unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{args:?}");
            assert_eq!(strings(&plan.args), args);
        }
        // Recording explicitly on is an ordinary managed session.
        let plan = build_launch_plan(
            ManagedHarness::Qwen,
            None,
            qwen_args(&["--chat-recording", "true"]),
            None,
        )
        .unwrap();
        assert_eq!(plan.mode, LaunchMode::Session);
    }

    #[test]
    fn qwen_one_shot_queries_block_adoption_but_interactive_seed_does_not() {
        for args in [
            &["-p", "summarize"][..],
            &["--prompt=summarize"],
            &["summarize the repo"],
            &["-m", "qwen3", "summarize"],
            &["--allowed-tools", "a", "b", "--", "summarize"],
            &["--debug", "false", "summarize"],
            &["--input-format", "stream-json"],
        ] {
            let native = qwen_args(args);
            assert!(
                !allows_native_session_adoption(ManagedHarness::Qwen, &native),
                "{args:?}"
            );
            assert!(!is_interactive_session_invocation(
                ManagedHarness::Qwen,
                &native
            ));
            let plan = build_launch_plan(ManagedHarness::Qwen, None, native, None).unwrap();
            assert_eq!(plan.mode, LaunchMode::Session, "{args:?}");
        }
        for args in [
            &[][..],
            &["-i", "summarize"],
            &["--prompt-interactive", "summarize"],
            &["summarize", "-i", "first"],
            // Option values and array values are not queries.
            &["-m", "qwen3"],
            &["--model", "qwen3", "--approval-mode", "auto-edit"],
            &["--allowed-tools", "run_shell_command", "read_file"],
            &["--yolo", "true"],
        ] {
            let native = qwen_args(args);
            assert!(
                allows_native_session_adoption(ManagedHarness::Qwen, &native),
                "{args:?}"
            );
            assert!(is_interactive_session_invocation(
                ManagedHarness::Qwen,
                &native
            ));
        }
    }

    #[test]
    fn qwen_yolo_avoids_duplicating_short_flag_or_approval_mode() {
        let mut plain = qwen_args(&["-m", "qwen3"]);
        apply_yolo(ManagedHarness::Qwen, &mut plain);
        assert_eq!(strings(&plain), ["-m", "qwen3", "--yolo"]);

        for already in [
            vec!["--yolo"],
            vec!["-y"],
            vec!["--approval-mode", "auto-edit"],
            vec!["--approval-mode=plan"],
        ] {
            let mut args = qwen_args(&already);
            apply_yolo(ManagedHarness::Qwen, &mut args);
            assert_eq!(strings(&args), already, "{already:?} must not duplicate");
        }
    }

    #[test]
    fn qwen_names_and_store_overrides_are_wired() {
        for name in ["qwen", "qwen-code", "qwencode"] {
            assert_eq!(ManagedHarness::from_name(name), Some(ManagedHarness::Qwen));
        }
        assert_eq!(ManagedHarness::Qwen.agent_kind(), AgentKind::QwenCode);
        assert_eq!(ManagedHarness::Qwen.executable(), "qwen");
        assert_eq!(ManagedHarness::Qwen.as_str(), "qwen");
        assert!(!ManagedHarness::Qwen.lacks_session_end_hook());
        assert_eq!(
            store_override_vars(ManagedHarness::Qwen),
            ["QWEN_RUNTIME_DIR", "QWEN_HOME"]
        );
        let home_only = |name: &str| (name == "QWEN_HOME").then(|| OsString::from("/stores/q"));
        assert_eq!(
            environment_session_dir_with(ManagedHarness::Qwen, None, None, home_only).as_deref(),
            Some(std::path::Path::new("/stores/q/projects"))
        );
        // `QWEN_RUNTIME_DIR` outranks `QWEN_HOME`, as in Qwen Code's storage.
        let both = |name: &str| match name {
            "QWEN_HOME" => Some(OsString::from("/stores/q")),
            "QWEN_RUNTIME_DIR" => Some(OsString::from("/runtime/q")),
            _ => None,
        };
        assert_eq!(
            environment_session_dir_with(ManagedHarness::Qwen, None, None, both).as_deref(),
            Some(std::path::Path::new("/runtime/q/projects"))
        );
    }

    /// A hermetic Qwen Code layout: system files live in the temp dir, never
    /// in the machine's real `/Library` or `/etc`.
    struct QwenSettingsFixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        home: PathBuf,
        cwd: PathBuf,
        env: Vec<(String, String)>,
    }

    impl QwenSettingsFixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let home = root.join("home");
            let cwd = root.join("repo");
            std::fs::create_dir_all(home.join(".qwen")).unwrap();
            std::fs::create_dir_all(cwd.join(".qwen")).unwrap();
            let env = vec![
                (
                    "QWEN_CODE_SYSTEM_SETTINGS_PATH".to_owned(),
                    root.join("system/settings.json").display().to_string(),
                ),
                (
                    "QWEN_CODE_SYSTEM_DEFAULTS_PATH".to_owned(),
                    root.join("system/system-defaults.json")
                        .display()
                        .to_string(),
                ),
            ];
            std::fs::create_dir_all(root.join("system")).unwrap();
            Self {
                _temp: temp,
                root,
                home,
                cwd,
                env,
            }
        }

        fn write(&self, path: &Path, body: &str) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }

        /// A settings file that only sets `advanced.runtimeOutputDir`.
        fn write_dir(&self, path: &Path, dir: &str) {
            self.write(
                path,
                &serde_json::json!({"advanced": {"runtimeOutputDir": dir}}).to_string(),
            );
        }

        /// An absolute path under the fixture, valid on every platform.
        fn abs(&self, name: &str) -> PathBuf {
            self.root.join(name)
        }

        fn abs_str(&self, name: &str) -> String {
            self.abs(name).display().to_string()
        }

        fn user(&self) -> PathBuf {
            self.home.join(".qwen/settings.json")
        }

        fn workspace(&self) -> PathBuf {
            self.cwd.join(".qwen/settings.json")
        }

        fn system(&self) -> PathBuf {
            self.root.join("system/settings.json")
        }

        fn set(&mut self, name: &str, value: &str) {
            self.env.push((name.to_owned(), value.to_owned()));
        }

        fn session_dir(&self) -> Option<PathBuf> {
            let env = self.env.clone();
            let get = move |name: &str| {
                env.iter()
                    .rev()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| OsString::from(value))
            };
            qwen_session_dir(&self.cwd, &self.home, &get)
        }
    }

    #[test]
    fn qwen_settings_runtime_output_dir_moves_the_session_store() {
        let mut fixture = QwenSettingsFixture::new();
        // No override anywhere: the adapter default (`~/.qwen/projects`).
        assert_eq!(fixture.session_dir(), None);

        // JSONC with a BOM and comments, as Qwen Code accepts it.
        fixture.write(
            &fixture.user(),
            "\u{feff}{\n  // moved by the user\n  \"advanced\": { /* inline */ \"runtimeOutputDir\": \"~/qwen-out\" },\n  \"url\": \"http://a//b\"\n}",
        );
        assert_eq!(
            fixture.session_dir(),
            Some(fixture.home.join("qwen-out/projects"))
        );

        // A relative value is taken against the launch checkout.
        fixture.write(
            &fixture.user(),
            r#"{"advanced": {"runtimeOutputDir": ".qwen-runtime"}}"#,
        );
        assert_eq!(
            fixture.session_dir(),
            Some(fixture.cwd.join(".qwen-runtime/projects"))
        );

        // `$NAME` / `${NAME}` expand from the launch environment.
        let out = fixture.abs_str("var-qwen");
        fixture.set("QWEN_OUT", &out);
        fixture.write(
            &fixture.user(),
            r#"{"advanced": {"runtimeOutputDir": "${QWEN_OUT}/runs"}}"#,
        );
        assert_eq!(
            fixture.session_dir(),
            Some(fixture.abs("var-qwen").join("runs").join("projects"))
        );
    }

    #[test]
    fn qwen_runtime_dir_precedence_matches_qwen_storage() {
        let mut fixture = QwenSettingsFixture::new();
        fixture.write_dir(&fixture.user(), &fixture.abs_str("from-user"));
        // The workspace layer overrides the user layer.
        fixture.write_dir(&fixture.workspace(), &fixture.abs_str("from-workspace"));
        assert_eq!(
            fixture.session_dir(),
            Some(fixture.abs("from-workspace").join("projects"))
        );
        // System settings override every other layer.
        fixture.write_dir(&fixture.system(), &fixture.abs_str("from-system"));
        assert_eq!(
            fixture.session_dir(),
            Some(fixture.abs("from-system").join("projects"))
        );
        // Settings outrank `QWEN_HOME`...
        let qwen_home = fixture.abs_str("qwen-home");
        fixture.set("QWEN_HOME", &qwen_home);
        assert_eq!(
            fixture.session_dir(),
            Some(fixture.abs("from-system").join("projects"))
        );
        // ...and `QWEN_RUNTIME_DIR` outranks settings.
        let runtime = fixture.abs_str("qwen-runtime");
        fixture.set("QWEN_RUNTIME_DIR", &runtime);
        assert_eq!(
            fixture.session_dir(),
            Some(fixture.abs("qwen-runtime").join("projects"))
        );
    }

    #[test]
    fn qwen_settings_follow_qwen_home_and_empty_values_reset() {
        let mut fixture = QwenSettingsFixture::new();
        // With `QWEN_HOME` set, the user layer is `$QWEN_HOME/settings.json`,
        // not `~/.qwen/settings.json`.
        let moved = fixture.root.join("moved-home");
        fixture.write_dir(
            &moved.join("settings.json"),
            &fixture.abs_str("from-moved-user"),
        );
        fixture.write_dir(&fixture.user(), &fixture.abs_str("from-default-user"));
        fixture.set("QWEN_HOME", &moved.display().to_string());
        assert_eq!(
            fixture.session_dir(),
            Some(fixture.abs("from-moved-user").join("projects"))
        );
        // An empty value in a higher layer resets to the default base,
        // which is `QWEN_HOME` here.
        fixture.write(
            &fixture.workspace(),
            r#"{"advanced": {"runtimeOutputDir": ""}}"#,
        );
        assert_eq!(fixture.session_dir(), Some(moved.join("projects")));
        // Malformed settings read as absent rather than failing the launch.
        fixture.write(&moved.join("settings.json"), "{ not json");
        fixture.write(&fixture.workspace(), "[1, 2]");
        assert_eq!(fixture.session_dir(), Some(moved.join("projects")));
    }

    #[test]
    fn qwen_folder_trust_keeps_the_workspace_layer_out() {
        let fixture = QwenSettingsFixture::new();
        let user_dir = fixture.abs_str("from-user");
        fixture.write(
            &fixture.user(),
            &serde_json::json!({
                "security": {"folderTrust": {"enabled": true}},
                "advanced": {"runtimeOutputDir": user_dir}
            })
            .to_string(),
        );
        fixture.write_dir(&fixture.workspace(), &fixture.abs_str("from-workspace"));
        assert_eq!(
            fixture.session_dir(),
            Some(fixture.abs("from-user").join("projects"))
        );
        // Control: with folder trust off (the default) the workspace wins.
        fixture.write(
            &fixture.user(),
            &serde_json::json!({
                "security": {"folderTrust": {"enabled": false}},
                "advanced": {"runtimeOutputDir": user_dir}
            })
            .to_string(),
        );
        assert_eq!(
            fixture.session_dir(),
            Some(fixture.abs("from-workspace").join("projects"))
        );
    }

    #[test]
    fn qwen_launch_plan_reads_the_settings_store() {
        let fixture = QwenSettingsFixture::new();
        fixture.write_dir(&fixture.user(), &fixture.abs_str("from-user"));
        let plan = build_launch_plan_with_env(
            ManagedHarness::Qwen,
            None,
            Vec::new(),
            None,
            &fixture.env,
            Some(LaunchRoots {
                home: &fixture.home,
                cwd: &fixture.cwd,
            }),
        )
        .unwrap();
        assert_eq!(
            plan.session_dir.as_deref(),
            Some(fixture.abs("from-user").join("projects").as_path())
        );
    }

    #[test]
    fn json_comment_stripping_leaves_strings_alone() {
        let input = "{\"a\": \"x // y /* z */\", // c\n \"b\": \"q\\\"//\" /* d\n e */}";
        let value: serde_json::Value = serde_json::from_str(&strip_json_comments(input)).unwrap();
        assert_eq!(value["a"], "x // y /* z */");
        assert_eq!(value["b"], "q\"//");
        assert_eq!(
            qwen_expand_env("$UNSET/${ALSO_UNSET}/$", |_| None),
            "$UNSET/${ALSO_UNSET}/$"
        );
    }

    #[test]
    fn junie_launch_resume_yolo_utility_and_home_override_are_wired() {
        for name in ["junie", "junie-cli"] {
            assert_eq!(ManagedHarness::from_name(name), Some(ManagedHarness::Junie));
        }
        assert_eq!(ManagedHarness::Junie.agent_kind(), AgentKind::Junie);
        assert_eq!(ManagedHarness::Junie.executable(), "junie");
        assert_eq!(ManagedHarness::Junie.as_str(), "junie");
        assert!(!ManagedHarness::Junie.lacks_session_end_hook());
        assert_eq!(store_override_vars(ManagedHarness::Junie), ["JUNIE_HOME"]);
        let get = |name: &str| (name == "JUNIE_HOME").then(|| OsString::from("/stores/j"));
        assert_eq!(
            environment_session_dir_with(ManagedHarness::Junie, None, None, get).as_deref(),
            Some(std::path::Path::new("/stores/j/sessions"))
        );

        let fresh = build_launch_plan(ManagedHarness::Junie, None, vec![], None).unwrap();
        assert_eq!(fresh.mode, LaunchMode::Session);
        assert!(fresh.args.is_empty());
        assert_eq!(fresh.expected_session_id, None);

        let resumed = build_launch_plan(
            ManagedHarness::Junie,
            None,
            vec![OsString::from("--model"), OsString::from("sonnet")],
            Some("session-261214-103654-1dby"),
        )
        .unwrap();
        assert_eq!(
            strings(&resumed.args),
            [
                "--model",
                "sonnet",
                "--session-id",
                "session-261214-103654-1dby",
                "--resume"
            ]
        );
        assert_eq!(
            resumed.expected_session_id.as_deref(),
            Some("session-261214-103654-1dby")
        );

        let explicit = build_launch_plan(
            ManagedHarness::Junie,
            None,
            vec![OsString::from(
                "--session-id=junie://sessions/session-261214-103654-1dby",
            )],
            Some("session-other"),
        )
        .unwrap();
        assert_eq!(
            explicit.expected_session_id.as_deref(),
            Some("session-261214-103654-1dby")
        );

        // A positional session link selects the session like `--session-id`,
        // so the run adds no second selector.
        let linked = build_launch_plan(
            ManagedHarness::Junie,
            None,
            vec![OsString::from(
                "junie://sessions/session-261214-103654-1dby",
            )],
            Some("session-other"),
        )
        .unwrap();
        assert_eq!(
            strings(&linked.args),
            ["junie://sessions/session-261214-103654-1dby"]
        );
        assert_eq!(
            linked.expected_session_id.as_deref(),
            Some("session-261214-103654-1dby")
        );

        // `--fork-session` writes a new session: the parent id is not expected.
        let forked = build_launch_plan(
            ManagedHarness::Junie,
            None,
            vec![
                OsString::from("--session-id"),
                OsString::from("session-261214-103654-1dby"),
                OsString::from("--fork-session"),
            ],
            Some("session-other"),
        )
        .unwrap();
        assert_eq!(forked.expected_session_id, None);

        for utility in [
            "update",
            "list-models",
            "cache",
            "teleport-session",
            "continue-session",
        ] {
            let plan = build_launch_plan(
                ManagedHarness::Junie,
                None,
                vec![OsString::from(utility)],
                None,
            )
            .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{utility}");
        }

        let mut args = vec![OsString::from("--model"), OsString::from("sonnet")];
        apply_yolo(ManagedHarness::Junie, &mut args);
        assert_eq!(strings(&args), ["--model", "sonnet", "--brave"]);
        apply_yolo(ManagedHarness::Junie, &mut args);
        assert_eq!(strings(&args), ["--model", "sonnet", "--brave"]);

        assert!(!allows_native_session_adoption(
            ManagedHarness::Junie,
            &[OsString::from("--task"), OsString::from("fix bug")]
        ));
        assert!(allows_native_session_adoption(
            ManagedHarness::Junie,
            &[OsString::from("--prompt"), OsString::from("fix bug")]
        ));
        // A positional task runs headless; an option's value is not one.
        for headless in [
            vec!["fix bug"],
            vec!["--model", "sonnet", "fix bug"],
            vec!["--brave", "true", "fix bug"],
            vec!["--act-as-interactive", "explain the build"],
        ] {
            let args: Vec<_> = headless.iter().map(OsString::from).collect();
            assert!(
                !allows_native_session_adoption(ManagedHarness::Junie, &args),
                "{headless:?}"
            );
        }
        for interactive in [vec!["--model", "sonnet"], vec!["--brave"]] {
            let args: Vec<_> = interactive.iter().map(OsString::from).collect();
            assert!(
                allows_native_session_adoption(ManagedHarness::Junie, &args),
                "{interactive:?}"
            );
        }
        for outside in [vec!["--acp", "true"], vec!["-p", "../other"]] {
            let plan = build_launch_plan(
                ManagedHarness::Junie,
                None,
                outside.iter().map(OsString::from).collect(),
                None,
            )
            .unwrap();
            assert_eq!(plan.mode, LaunchMode::Passthrough, "{outside:?}");
        }
    }
}
