//! `ai-memory doctor` — capture-coverage check.
//!
//! Capture is silently gated on each harness having an ai-memory hook
//! installed: a harness with no hook still writes its own local session
//! transcripts, but nothing reaches the server, and nothing today reconciles
//! "this harness ran in this project" against "this harness captured nothing".
//! An operator who believes all their harnesses feed one memory is then
//! quietly wrong (audit finding F1 — Kimi ran on a project for weeks with no
//! hook and zero captured sessions).
//!
//! This command makes that gap visible. For the current project it enumerates
//! the local native session stores of every known harness (reusing the
//! read-only workstream adapters, so the per-harness path encoding lives in
//! exactly one place), asks the server how many sessions it captured per agent
//! (`GET /admin/sessions/by-agent`), and warns when a harness has recent local
//! sessions here but zero captured ones — with the exact `install-hooks`
//! command to close the gap.
//!
//! It never opens the store directly; the server remains the source of truth
//! for the captured side, and the local side is read-only.
//!
//! It also reports configuration agentmemory left behind (an MCP server entry
//! or a guideline block in a rules file) with the line to fix by hand; see
//! [`super::agentmemory_residue`]. That check only reads.

mod hermes;
mod presentation;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use ai_memory_core::AgentKind;
use ai_memory_hooks::CaptureDisposition;
use ai_memory_workstream::{
    LaunchRoots, ManagedHarness, build_launch_plan_with_env_lookup, list_native_sessions,
    native_memory_dir,
};

use super::show::terminal_text;
use crate::config::Config;
use crate::http_client::{ServerEndpoint, get_json};

/// Every harness with a read-only native-session adapter. Variants that share
/// an [`AgentKind`] (Kiro v2/v3, OpenCode v1/v2) are both scanned — they read
/// distinct on-disk stores — and their local counts fold together under the
/// one agent kind the server records.
pub(crate) const SCANNED_HARNESSES: &[ManagedHarness] = &[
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
    ManagedHarness::Copilot,
    ManagedHarness::Gemini,
    ManagedHarness::Qwen,
    ManagedHarness::Junie,
];

/// Cap the per-harness enumeration. A project with more local sessions than
/// this for one harness is already captured or not; the exact count past the
/// cap does not change any verdict.
const SCAN_LIMIT: usize = 1_000;

/// A data directory, or its parent, that grants write access to another local
/// account. Capture state lives under the data dir and the hook spool holds the
/// bearer its entries carry, so an account that can write the directory can
/// replace the spool and read it out; one that can write the parent can rename
/// the directory away and put its own in place.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct SharedDataDir {
    path: String,
    /// The octal mode the platform reported, e.g. `0777`.
    mode: String,
}

/// One agent kind's local (on-disk) session tally for the current project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalScan {
    agent: AgentKind,
    /// Local native sessions for this cwd across every harness of this kind.
    total: usize,
    /// Of those, how many were updated within the "recent" window.
    recent: usize,
}

/// A per-agent capture-coverage verdict for the current project.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct CoverageRow {
    agent: String,
    local_total: usize,
    local_recent: usize,
    captured: Option<u64>,
    /// True when the harness ran here recently but captured nothing — the
    /// high-confidence "hook is missing" signal.
    uncaptured: Option<bool>,
    mixed_capture_sessions: Option<u64>,
}

impl CoverageRow {
    /// The single, deliberately conservative verdict: a harness that produced
    /// recent local sessions in this project yet has zero captured sessions is
    /// almost certainly missing its hook. Anything else is left un-flagged —
    /// one captured session proves the hook works, and a purely historical
    /// local store (nothing recent) is not actionable. Session-id reuse across
    /// `--resume` means N local files can legitimately map to one server
    /// session, so a partial (nonzero-but-fewer) count is never treated as a
    /// gap.
    fn compute_uncaptured(local_recent: usize, captured: u64) -> bool {
        local_recent > 0 && captured == 0
    }
}

/// The captured side: `GET /admin/sessions/by-agent` returns per-agent session
/// counts keyed by the stored kebab-case agent kind (`AgentKind::as_str`).
#[derive(Debug, Deserialize)]
struct ByAgentResponse {
    by_agent: Vec<AgentCount>,
}

#[derive(Debug, Deserialize)]
struct AgentCount {
    agent: String,
    sessions: u64,
    #[serde(default)]
    mixed_capture_sessions: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
struct ProjectCoordinateReport {
    local: super::hook_capture::RepositoryCoordinateEvidence,
    server: Option<ai_memory_store::ProjectCoordinateDiagnostic>,
    server_problem: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct CaptureCoverageProblem {
    reason: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct OperatorIdentity {
    version: String,
    level: String,
    operator: Option<String>,
    distinguishes_operators: bool,
}

async fn read_identity(ep: &ServerEndpoint) -> Option<OperatorIdentity> {
    let i18n = &ep.i18n;
    match get_json::<OperatorIdentity>(ep, "/identity", &[]).await {
        Ok(identity) => Some(identity),
        Err(error) if super::is_scope_not_found(&error) => None,
        Err(_) => {
            eprintln!(
                "{}",
                i18n.text(
                    "cli-doctor-machine-identity-is-unavailable-showing-capture-coverage-only"
                )
            );
            None
        }
    }
}

/// The full report, also the JSON output shape.
#[derive(Debug, Serialize)]
struct DoctorReport {
    workspace: String,
    project: String,
    server: String,
    since_days: u32,
    rows: Vec<CoverageRow>,
    capture_coverage_problem: Option<CaptureCoverageProblem>,
    /// The agent kinds (kebab form) flagged as uncaptured, for quick scripting.
    uncaptured: Vec<String>,
    /// Set when the nearest `.ai-memory.toml`'s `[capture]` section is
    /// `PolicyState::Invalid`. This fails CLOSED (every file/shell tool event
    /// is reduced to metadata until the marker is fixed; nothing leaks), but
    /// with no other signal anywhere that the marker stopped working as
    /// configured, so `doctor` is the one place that surfaces it.
    marker_capture_problem: Option<MarkerCaptureProblem>,
    capture_owner_active: bool,
    identity: Option<OperatorIdentity>,
    /// From `identity.level`: `anonymous` only when the server has no bearer
    /// configured. `None` when the identity was unavailable.
    auth_posture: Option<crate::local_auth::AuthPosture>,
    project_coordinate: Option<ProjectCoordinateReport>,
    /// Native "memory" stores found for harnesses that keep one, and whether
    /// the nearest marker would exclude a read of them (harness-issue
    /// #1003). Only Claude Code's location is known today; harnesses with no
    /// established convention are simply absent from this list.
    native_memory: Vec<NativeMemoryReport>,
    /// The local hook spool: events waiting for the server, and whether it is
    /// full and dropping newly captured events.
    spool: super::hook_spool::SpoolHealth,
    /// Set when the data dir, or its parent, grants write access to another
    /// local account: the hook spool lives there and its entries carry the
    /// bearer. Absent when the posture is owner-only, and on Windows, whose
    /// access control lists the mode bits do not describe.
    #[serde(skip_serializing_if = "Option::is_none")]
    data_dir_shared: Option<SharedDataDir>,
    /// Nothing answered at the server URL; capture counts are unavailable and
    /// hook events are being spooled.
    server_unreachable: bool,
    /// Whether Codex will run the installed ai-memory hooks, from Codex
    /// itself. `None` when no ai-memory Codex hook is installed or Codex could
    /// not be asked.
    codex_hooks: Option<super::codex_hook_trust::CodexHookTrust>,
    /// agentmemory MCP entries and rules-file guideline blocks still present
    /// after a migration. Detected only; never changed.
    agentmemory_residue: Vec<super::agentmemory_residue::ResidueFinding>,
    /// The ai-memory marketplace plugins installed for Claude Code and Codex,
    /// with version skew and any parallel settings-file wiring (#1166).
    plugins: Vec<PluginReport>,
    /// Meta Muse Code's settings file, when there is one: whether ai-memory's
    /// hooks and MCP entry are in it, and the two shapes that break Muse.
    muse: Option<MuseReport>,
    /// Every Hermes Agent home (the root and each profile) with a
    /// `config.yaml`: which ai-memory hook events it wires and which of
    /// those its own allowlist does not approve.
    hermes: Vec<hermes::HermesProfileReport>,
    /// Set when the Windows logon entry `setup` wrote for this data dir names
    /// an `ai-memory.exe` that is no longer on disk (#1280). Omitted
    /// otherwise, so the JSON shape is unchanged when there is nothing to say.
    #[serde(skip_serializing_if = "Option::is_none")]
    windows_logon: Option<super::user_service::MissingLogonBinary>,
}

/// One installed ai-memory marketplace plugin and what else wires the same
/// harness.
#[derive(Debug, Clone, Serialize)]
struct PluginReport {
    #[serde(flatten)]
    plugin: super::agent_plugins::InstalledPlugin,
    /// This binary's version, for the skew check.
    binary_version: &'static str,
    /// Settings-file ai-memory hooks for the same harness.
    settings_hooks: Option<PathBuf>,
    /// The managed routing skills installed in the harness's skill dir too.
    installed_skills: Option<PathBuf>,
    /// A settings-file `ai-memory` MCP entry for the same harness.
    settings_mcp: Option<PathBuf>,
    /// A Claude Code setting that stops plugin hooks from running.
    hooks_disabled_by: Option<&'static str>,
    /// Claude Code events whose installed ai-memory handler carries no
    /// timeout, so the harness's 600-second default applies (#2621).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    hooks_without_timeout: Vec<String>,
    /// Codex: whether Codex will run the plugin's hooks.
    hook_trust: Option<super::codex_hook_trust::CodexHookTrust>,
}

#[derive(Debug, Clone, Serialize)]
struct MarkerCaptureProblem {
    classification: &'static str,
}

#[derive(Debug, Clone, Serialize)]
struct NativeMemoryReport {
    agent: String,
    path: String,
    file_count: usize,
    /// One of `"excluded"`, `"not excluded"`, `"marker invalid"`, or
    /// `"metadata only"` (an active, valid policy whose extraction for this
    /// specific probe fell back to the metadata-only disposition — kept
    /// distinct from `"not excluded"` rather than folded into it, since the
    /// two mean different things: the dispositions are mapped one-to-one,
    /// never collapsed).
    status: String,
}

/// Fold the raw per-harness local scans and the server's captured counts into
/// one row per agent kind. Pure: no IO, so the verdict logic is unit-tested
/// directly. Rows for agent kinds that neither ran locally nor captured
/// anything are dropped — only harnesses that touched this project are worth
/// showing.
pub(crate) fn build_rows(
    local: &[LocalScan],
    captured: &BTreeMap<String, u64>,
) -> Vec<CoverageRow> {
    // Aggregate local scans by agent kind (Kiro v2/v3, OpenCode v1/v2 collapse).
    let mut by_agent: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for scan in local {
        let entry = by_agent.entry(scan.agent.as_str().to_string()).or_default();
        entry.0 += scan.total;
        entry.1 += scan.recent;
    }

    // Union of "ran locally" and "captured on the server".
    let mut agents: Vec<String> = by_agent.keys().cloned().collect();
    for agent in captured.keys() {
        if !by_agent.contains_key(agent) {
            agents.push(agent.clone());
        }
    }
    agents.sort();
    agents.dedup();

    let mut rows: Vec<CoverageRow> = agents
        .into_iter()
        .map(|agent| {
            let (local_total, local_recent) = by_agent.get(&agent).copied().unwrap_or((0, 0));
            let captured = captured.get(&agent).copied().unwrap_or(0);
            let uncaptured = CoverageRow::compute_uncaptured(local_recent, captured);
            CoverageRow {
                agent,
                local_total,
                local_recent,
                captured: Some(captured),
                uncaptured: Some(uncaptured),
                mixed_capture_sessions: None,
            }
        })
        .filter(|row| row.local_total > 0 || row.captured.is_some_and(|count| count > 0))
        .collect();

    // Surface the actionable warnings first, then a stable alphabetical order.
    rows.sort_by(|a, b| {
        b.uncaptured
            .unwrap_or(false)
            .cmp(&a.uncaptured.unwrap_or(false))
            .then_with(|| a.agent.cmp(&b.agent))
    });
    rows
}

/// Enumerate local native sessions for `cwd` across every scanned harness.
/// Read-only. A harness whose store is unreadable, absent, or unsupported
/// simply contributes nothing — the command never invents a gap it cannot see.
/// `env` is the environment `Config::load` captured.
pub(crate) async fn scan_local(
    home: &Path,
    cwd: &Path,
    since_days: u32,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Vec<LocalScan> {
    scan_local_with(home, cwd, since_days, |harness| {
        relocated_session_dir(harness, home, cwd, env)
    })
    .await
}

/// Where `harness` keeps its sessions when `env` relocates its home
/// (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `KIMI_CODE_HOME`, …), via the same
/// launch-plan resolver `ai-memory run` uses. `None` means the default
/// `$HOME`-relative store. `env` is the environment `Config::load` captured,
/// never the live one (invariant 1).
pub(crate) fn relocated_session_dir(
    harness: ManagedHarness,
    home: &Path,
    cwd: &Path,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    relocated_session_dir_at(harness, home, cwd, |name: &str| env(name))
}

/// [`relocated_session_dir`] with the environment passed in.
///
/// Qwen Code also moves its store through settings files read against the
/// checkout, and resolves `~` and relative paths in its variables, so it gets
/// the launch roots `run` passes; without them doctor and backfill would look
/// somewhere `run` does not. Every other adapter keeps its environment-only
/// resolution here.
fn relocated_session_dir_at(
    harness: ManagedHarness,
    home: &Path,
    cwd: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString> + Copy,
) -> Option<PathBuf> {
    let roots = (harness == ManagedHarness::Qwen).then_some(LaunchRoots { home, cwd });
    build_launch_plan_with_env_lookup(harness, None, Vec::new(), None, env, roots)
        .ok()
        .and_then(|plan| plan.session_dir)
}

/// [`relocated_session_dir`] reading the relocation variables through `env`,
/// for `setup`, which reads the environment `Config::load` captured.
pub(crate) fn relocated_session_dir_with(
    harness: ManagedHarness,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    ai_memory_workstream::build_launch_plan_with_env_lookup(
        harness,
        None,
        Vec::new(),
        None,
        |name: &str| env(name),
        None,
    )
    .ok()
    .and_then(|plan| plan.session_dir)
}

/// Harnesses whose native "memory" store location is known, so `doctor` can
/// report on it (harness-issue #1003). Only Claude Code's is established
/// today — `~/.claude/projects/<project>/memory/`, found via
/// [`native_memory_dir`]'s content-based match rather than a guessed,
/// platform-specific directory name. A harness left out of this list simply
/// produces no report line, which is the documented behavior for "location
/// unknown" rather than an error.
const HARNESSES_WITH_KNOWN_NATIVE_MEMORY: &[ManagedHarness] =
    &[ManagedHarness::Claude, ManagedHarness::Antigravity];

fn count_regular_files_recursive(dir: &Path) -> usize {
    let mut count = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_file() {
                count += 1;
            } else if ft.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    count
}

fn synthetic_read_probe(harness: ManagedHarness, probe_path: &Path) -> serde_json::Value {
    match harness {
        ManagedHarness::Antigravity => serde_json::json!({
            "toolCall": {
                "name": "view_file",
                "args": { "AbsolutePath": probe_path.to_string_lossy() },
            }
        }),
        _ => serde_json::json!({
            "tool_name": "Read",
            "tool_input": { "file_path": probe_path.to_string_lossy() },
        }),
    }
}

/// For every harness in [`HARNESSES_WITH_KNOWN_NATIVE_MEMORY`] that actually
/// has a memory store for this checkout, report its location, how many
/// files it holds, and whether the nearest marker would exclude a read of
/// it.
///
/// `cwd` is resolved to the repository root first (worktrees and
/// subdirectories collapse onto it): Claude Code keys its auto-memory by
/// repository root, so [`native_memory_dir`] -- which only matches a session
/// recorded for the exact cwd it is given -- would otherwise find nothing
/// when `doctor` runs from a subdirectory or a linked worktree.
///
/// The exclusion check reuses two already-verified read-only facts rather
/// than re-deriving anything: [`super::hook_capture::capture_config_problem`]
/// (a broken marker is reported as `"marker invalid"`, the same diagnosis
/// `doctor`'s other check makes) and, when the marker parses and compiles,
/// [`ai_memory_hooks::CapturePolicy::inspect`] on a synthetic read of one
/// file inside the store — the exact evaluation the native hook performs on
/// a real `Read` tool call, just never sent anywhere. Every
/// `CaptureDisposition` maps to its own distinct status string; none are
/// folded together.
fn native_memory_reports(
    home: &Path,
    cwd: &Path,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Vec<NativeMemoryReport> {
    native_memory_reports_with(home, cwd, |harness, repo_root| {
        relocated_session_dir(harness, home, repo_root, env)
    })
}

/// [`native_memory_reports`] with the relocation lookup passed in, for the
/// same reason as [`scan_local_with`]: tests pass `|_, _| None` so a
/// developer's `CLAUDE_CONFIG_DIR` cannot hide a fixture planted under a
/// temporary `$HOME`. The lookup receives the resolved repository root.
fn native_memory_reports_with(
    home: &Path,
    cwd: &Path,
    session_dir_for: impl Fn(ManagedHarness, &Path) -> Option<PathBuf>,
) -> Vec<NativeMemoryReport> {
    let repo_root =
        ai_memory_consolidate::discover_main_repo_root(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let Some(repo_root_str) = repo_root.to_str() else {
        return Vec::new();
    };
    let mut reports = Vec::new();
    for &harness in HARNESSES_WITH_KNOWN_NATIVE_MEMORY {
        let session_dir = session_dir_for(harness, &repo_root);
        let Some(memory_dir) = native_memory_dir(harness, home, &repo_root, session_dir.as_deref())
        else {
            continue;
        };
        let file_count = match harness {
            ManagedHarness::Antigravity => count_regular_files_recursive(&memory_dir),
            _ => std::fs::read_dir(&memory_dir)
                .map(|entries| {
                    entries
                        .filter_map(Result::ok)
                        .filter(|entry| entry.file_type().is_ok_and(|ft| ft.is_file()))
                        .count()
                })
                .unwrap_or(0),
        };
        let status = if super::hook_capture::capture_config_problem(repo_root_str).is_some() {
            "marker invalid"
        } else {
            let policy = super::hook_capture::capture_policy(repo_root_str);
            let probe_path = memory_dir.join("probe.md");
            let raw = synthetic_read_probe(harness, &probe_path);
            let decision = policy.inspect(harness.agent_kind(), &raw, repo_root_str);
            match decision.protocol().disposition() {
                CaptureDisposition::Drop => "excluded",
                CaptureDisposition::Keep => "not excluded",
                CaptureDisposition::MetadataOnly => "metadata only",
            }
        };
        reports.push(NativeMemoryReport {
            agent: harness.agent_kind().as_str().to_owned(),
            path: memory_dir.display().to_string(),
            file_count,
            status: status.to_owned(),
        });
    }
    reports
}

/// [`scan_local`] with the relocation lookup passed in. A test that plants a
/// fixture under a temporary `$HOME` passes `|_| None`, so no relocation
/// variable can move the store away from that `$HOME`.
async fn scan_local_with(
    home: &Path,
    cwd: &Path,
    since_days: u32,
    session_dir_for: impl Fn(ManagedHarness) -> Option<PathBuf>,
) -> Vec<LocalScan> {
    let recent_cutoff = recent_cutoff(SystemTime::now(), since_days);
    let mut scans = Vec::new();
    for &harness in SCANNED_HARNESSES {
        // Honor harness home relocations (see `relocated_session_dir`); fall
        // back to the default $HOME-relative store when there is none.
        let session_dir = session_dir_for(harness);
        let Ok(sessions) =
            list_native_sessions(harness, home, cwd, session_dir.as_deref(), SCAN_LIMIT).await
        else {
            continue;
        };
        if sessions.is_empty() {
            continue;
        }
        let recent = sessions
            .iter()
            .filter(|s| is_recent(s.updated_at, recent_cutoff))
            .count();
        scans.push(LocalScan {
            agent: harness.agent_kind(),
            total: sessions.len(),
            recent,
        });
    }
    scans
}

/// The lower time bound for "recent"; `None` means every session counts
/// (`--since-days 0`).
fn recent_cutoff(now: SystemTime, since_days: u32) -> Option<SystemTime> {
    if since_days == 0 {
        return None;
    }
    now.checked_sub(Duration::from_secs(u64::from(since_days) * 86_400))
}

fn is_recent(updated_at: SystemTime, cutoff: Option<SystemTime>) -> bool {
    match cutoff {
        None => true,
        Some(cutoff) => updated_at >= cutoff,
    }
}

async fn project_coordinate_report(
    ep: &ServerEndpoint,
    identity_cwd: &str,
    marker: &crate::marker::MarkerInspection,
    workspace: &str,
    project: &str,
    explicit_workspace: Option<&str>,
    explicit_project: Option<&str>,
) -> ProjectCoordinateReport {
    let mut inspection = super::hook_capture::inspect_repository_coordinate(
        identity_cwd,
        marker,
        explicit_workspace,
        explicit_project,
    );
    if let Some(message) = dropped_remote_message(&inspection, workspace, project) {
        inspection.evidence.messages.push(message);
    }
    let mut query = vec![("workspace", workspace), ("project", project)];
    if let Some(repository) = inspection.repository.as_ref() {
        query.push(("identity", repository.identity.as_str()));
        query.push(("identity_source", repository.source.as_str()));
        if let Some(style) = inspection.evidence.identity_style.as_deref() {
            query.push(("identity_style", style));
        }
    }
    match get_json::<ai_memory_store::ProjectCoordinateDiagnostic>(
        ep,
        "/admin/project-coordinate",
        &query,
    )
    .await
    {
        Ok(server) => ProjectCoordinateReport {
            local: inspection.evidence,
            server: Some(server),
            server_problem: None,
        },
        Err(error) => ProjectCoordinateReport {
            local: inspection.evidence,
            server: None,
            server_problem: Some(ai_memory_core::Sanitizer::builtin().scrub(&error.to_string())),
        },
    }
}

/// Upgrade note for a checkout whose git remote the server rejects (#3147).
/// Capture always routed it by folder name, but CLI commands before the fix
/// named it from the remote, so pages, messages or runs they wrote can sit in
/// a second project. `merge-project` joins the two losslessly.
fn dropped_remote_message(
    inspection: &super::hook_capture::RepositoryCoordinateInspection,
    workspace: &str,
    project: &str,
) -> Option<String> {
    let old = inspection
        .dropped_remote_name
        .as_deref()
        .filter(|old| *old != project)?;
    Some(format!(
        "the git remote is not an identity the server accepts, so capture routes this \
         checkout by name; earlier CLI versions used project {old} instead. If it \
         exists, join it losslessly: ai-memory merge-project --workspace {workspace} \
         --from {old} --into {project} --confirm"
    ))
}

/// Run the capture-coverage doctor.
///
/// # Errors
/// Returns an error when the current scope cannot be resolved, the working
/// directory is unreadable, or the server cannot be reached / its response
/// cannot be parsed.
pub async fn run(config: &Config, args: crate::cli::DoctorArgs) -> Result<()> {
    let i18n = &config.i18n;
    let (identity_cwd, lookup_cwd) = super::scope_directories(config).ok_or_else(|| {
        anyhow::anyhow!(
            "{}",
            i18n.text("cli-doctor-resolving-the-current-working-directory")
        )
    })?;
    let explicit_scope = args
        .workspace
        .as_deref()
        .filter(|value| !value.is_empty())
        .is_some()
        && args
            .project
            .as_deref()
            .filter(|value| !value.is_empty())
            .is_some();
    let marker = if explicit_scope {
        crate::marker::MarkerInspection {
            status: "bypassed_explicit_scope",
            fields: crate::marker::RoutingFields::default(),
            scope: None,
            route_identity: None,
        }
    } else {
        let marker =
            crate::marker::inspect_scope_for(&lookup_cwd, &identity_cwd, &config.runtime_env);
        if marker.status == "invalid_home_routes" {
            anyhow::bail!(
                "{}",
                i18n.text(
                    "cli-doctor-invalid-home-route-map-doctor-did-not-query-a-fallback-server-scope"
                )
            );
        }
        marker
    };
    let scope_marker = marker
        .scope
        .clone()
        .map(|scope| (scope, identity_cwd.clone(), lookup_cwd.clone()));
    let (workspace, project) = super::resolve_scope_with_marker(
        config,
        args.workspace.as_deref(),
        args.project.as_deref(),
        scope_marker,
        false,
    )?;

    let cwd = PathBuf::from(&identity_cwd);
    let home = super::run::native_home(config)
        .context(i18n.text("cli-backfill-locating-the-local-harness-session-stores"))?;

    let ep = ServerEndpoint::for_checkout(config).await?;
    let project_coordinate = Some(
        project_coordinate_report(
            &ep,
            &identity_cwd,
            &marker,
            &workspace,
            &project,
            args.workspace.as_deref(),
            args.project.as_deref(),
        )
        .await,
    );
    let spool = super::hook_spool::spool_health(&super::hook_spool::spool_dir(&config.data_dir));
    let data_dir_shared = shared_data_dir(&config.data_dir);
    let mut server_unreachable = false;
    let mut capture_coverage_problem = None;
    let captured = match get_json::<ByAgentResponse>(
        &ep,
        "/admin/sessions/by-agent",
        &[
            ("workspace", workspace.as_str()),
            ("project", project.as_str()),
        ],
    )
    .await
    {
        Ok(response) => response.by_agent,
        Err(error) if super::is_scope_not_found(&error) => Vec::new(),
        Err(error) if crate::http_client::server_unreachable(&error) => {
            server_unreachable = true;
            capture_coverage_problem = Some(CaptureCoverageProblem {
                reason: "the server did not answer; captured counts are unavailable".to_owned(),
            });
            Vec::new()
        }
        Err(error) if super::is_scope_ambiguous(&error) => {
            capture_coverage_problem = Some(CaptureCoverageProblem {
                reason: "server scope is ambiguous; captured counts are unavailable".to_owned(),
            });
            Vec::new()
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!("asking the server for captured session counts for {workspace}/{project}")
            });
        }
    };

    let identity = read_identity(&ep).await;
    let env = |name: &str| config.runtime_env.var_os(name);
    let local = scan_local(&home, &cwd, args.since_days, &env).await;

    let counts = captured
        .iter()
        .map(|count| (count.agent.clone(), count.sessions))
        .collect();
    let mut rows = build_rows(&local, &counts);
    for row in &mut rows {
        if capture_coverage_problem.is_some() {
            row.captured = None;
            row.uncaptured = None;
        }
        row.mixed_capture_sessions = captured
            .iter()
            .find(|count| count.agent == row.agent)
            .and_then(|count| count.mixed_capture_sessions);
    }
    let uncaptured: Vec<String> = rows
        .iter()
        .filter(|r| r.uncaptured == Some(true))
        .map(|r| r.agent.clone())
        .collect();

    let marker_capture_problem = cwd.to_str().and_then(|cwd| {
        super::hook_capture::capture_config_problem(cwd).map(|_| MarkerCaptureProblem {
            classification: "settings_marker_invalid",
        })
    });

    let native_memory = native_memory_reports(&home, &cwd, &env);
    let codex_hooks = codex_hook_trust(&config.runtime_env, &cwd).await;
    let repo_root =
        ai_memory_consolidate::discover_main_repo_root(&cwd).unwrap_or_else(|_| cwd.clone());
    let agentmemory_residue = super::agentmemory_residue::scan(
        &home,
        &repo_root,
        &super::agentmemory_residue::mcp_config_candidates(&repo_root, &env),
    );

    let plugins = plugin_reports(&home, &cwd, &|name| {
        config
            .runtime_env
            .process_env()
            .iter()
            .find(|(key, _)| key.as_os_str() == name)
            .map(|(_, value)| value.clone())
    })
    .await;

    let muse = super::install_hooks::muse_settings_path(&config.runtime_env)
        .ok()
        .and_then(|path| muse_report(&path));
    let hermes = hermes::hermes_root(&config.runtime_env, Some(&home))
        .map(|root| hermes::reports(&root))
        .unwrap_or_default();

    // Local, like the spool: a quarantined binary leaves no server to ask.
    let windows_logon = super::user_service::check_logon_binary(&config.data_dir);

    let auth_posture = identity.as_ref().map(|identity| {
        crate::local_auth::AuthPosture::classify(identity.level == "anonymous", &ep.url)
    });
    let report = DoctorReport {
        auth_posture,
        workspace,
        project,
        server: ep.url.clone(),
        since_days: args.since_days,
        rows,
        capture_coverage_problem,
        uncaptured,
        marker_capture_problem,
        capture_owner_active: config.runtime_env.capture_owner_active(),
        identity,
        project_coordinate,
        native_memory,
        spool,
        data_dir_shared,
        server_unreachable,
        codex_hooks,
        agentmemory_residue,
        plugins,
        muse,
        hermes,
        windows_logon,
    };

    if args.json {
        let json = serde_json::to_string_pretty(&report)?;
        crate::terminal::write_stdout(format_args!("{json}\n"))?;
    } else {
        let mut terminal = crate::terminal::Terminal::stdout(&config.runtime_env);
        presentation::render(&config.i18n, &report, &mut terminal);
        terminal.finish()?;
    }
    Ok(())
}

/// The trust state of the installed ai-memory Codex hooks, when there are
/// any: asking Codex starts it, so a machine without ai-memory's Codex hooks
/// is left alone.
pub(super) async fn codex_hook_trust(
    env: &crate::config::RuntimeEnv,
    cwd: &Path,
) -> Option<super::codex_hook_trust::CodexHookTrust> {
    let hooks_file = super::install_hooks::codex_hooks_path(env).ok()?;
    let installed = std::fs::read_to_string(&hooks_file).ok()?;
    if !installed.contains("ai-memory") {
        return None;
    }
    super::codex_hook_trust::probe(
        Path::new("codex"),
        super::codex_hook_trust::HookSource::File(&hooks_file),
        cwd,
    )
    .await
}

/// What `doctor` reads from Meta Muse Code's `settings.json`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct MuseReport {
    settings: String,
    /// The `hooks` key carries `install-hooks --agent muse` entries.
    hooks_wired: bool,
    /// The server map holding an `ai-memory` entry, if any.
    mcp_entry: Option<&'static str>,
    /// Both `mcpServers` and `mcp_servers` are present: Muse then ignores
    /// every MCP server.
    conflicting_server_maps: bool,
    /// No `schema_version`: every muse command fails at startup.
    schema_version_missing: bool,
}

/// [`MuseReport`] for the settings file at `path`; `None` when it does not
/// exist or is not a JSON object.
fn muse_report(path: &Path) -> Option<MuseReport> {
    let text = super::apply_shared::read_config(path).ok()?;
    let root: serde_json::Value = serde_json::from_str(&text).ok()?;
    let root = root.as_object()?;
    let mcp_entry = ["mcpServers", "mcp_servers"].into_iter().find(|key| {
        root.get(*key)
            .and_then(|servers| servers.get("ai-memory"))
            .is_some()
    });
    Some(MuseReport {
        settings: path.display().to_string(),
        hooks_wired: super::install_hooks::settings_file_carries_ai_memory_hooks(path),
        mcp_entry,
        conflicting_server_maps: root.contains_key("mcpServers")
            && root.contains_key("mcp_servers"),
        schema_version_missing: !root.contains_key("schema_version"),
    })
}

/// Human lines for Muse's settings file; empty without one.
fn render_muse(i18n: &ai_memory_core::i18n::Localizer, report: Option<&MuseReport>) -> String {
    let Some(report) = report else {
        return String::new();
    };
    let mut out = i18n.format(
        "cli-doctor-muse-hooks-mcp-entry",
        &[
            ("value0", report.settings.to_string()),
            (
                "value1",
                (if report.hooks_wired {
                    "wired"
                } else {
                    "not wired: run `ai-memory install-hooks --agent muse --apply`"
                })
                .to_string(),
            ),
            (
                "value2",
                report
                    .mcp_entry
                    .map_or_else(|| "absent".to_owned(), |key| format!("under `{key}`"))
                    .to_string(),
            ),
        ],
    );
    if report.conflicting_server_maps {
        out.push_str(&i18n.format("cli-doctor-has-both-mcpservers-and-mcp-servers-so-muse-ignores-every-mcp-server-move-th", &[("value0", report.settings.to_string())]));
    }
    if report.schema_version_missing {
        out.push_str(&i18n.format("cli-doctor-has-no-schema-version-so-every-muse-command-fails-at-startup-add-schema-vers", &[("value0", report.settings.to_string())]));
    }
    out
}

/// The installed ai-memory plugins, each with what else wires its harness.
/// Asking Codex for hook trust starts it, so that runs only when the Codex
/// plugin is enabled.
async fn plugin_reports(
    home: &Path,
    cwd: &Path,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<PluginReport> {
    use super::agent_plugins::PluginHarness;
    let mut reports = Vec::new();
    for plugin in super::agent_plugins::installed(home, env) {
        let mut report = PluginReport {
            binary_version: env!("CARGO_PKG_VERSION"),
            settings_hooks: None,
            installed_skills: None,
            settings_mcp: None,
            hooks_disabled_by: None,
            hooks_without_timeout: Vec::new(),
            hook_trust: None,
            plugin,
        };
        match report.plugin.harness {
            PluginHarness::ClaudeCode => {
                let root = super::agent_plugins::claude_root(home, env);
                let user = root.join("settings.json");
                let project = super::install_hooks::project_claude_settings_local(cwd);
                report.settings_hooks = [user.clone(), project]
                    .into_iter()
                    .find(|path| super::install_hooks::settings_file_carries_ai_memory_hooks(path));
                let skills = root.join("skills");
                report.installed_skills = managed_skill_installed(&skills).then_some(skills);
                // `install-mcp`'s target: `.claude.json` in CLAUDE_CONFIG_DIR
                // when set, else in the home.
                let mcp = super::path_util::claude_config_dir(env("CLAUDE_CONFIG_DIR"))
                    .unwrap_or_else(|| home.to_path_buf())
                    .join(".claude.json");
                report.settings_mcp = json_mcp_entry(&mcp).then_some(mcp);
                report.hooks_disabled_by = claude_hooks_disabled_by(&user);
                report.hooks_without_timeout = report
                    .settings_hooks
                    .as_deref()
                    .map(claude_events_without_timeout)
                    .unwrap_or_default();
            }
            PluginHarness::Codex => {
                let codex = super::agent_plugins::codex_home(home, env);
                let hooks = codex.join("hooks.json");
                report.settings_hooks = std::fs::read_to_string(&hooks)
                    .is_ok_and(|text| text.contains("ai-memory") && text.contains(" hook --event "))
                    .then_some(hooks);
                let config = codex.join("config.toml");
                report.settings_mcp = super::apply_shared::read_config(&config)
                    .ok()
                    .and_then(|text| text.parse::<toml_edit::DocumentMut>().ok())
                    .is_some_and(|doc| {
                        doc.get("mcp_servers")
                            .and_then(|servers| servers.get("ai-memory"))
                            .is_some()
                    })
                    .then_some(config);
                if report.plugin.enabled {
                    report.hook_trust = super::codex_hook_trust::probe(
                        Path::new("codex"),
                        super::codex_hook_trust::HookSource::Plugin(
                            super::agent_plugins::PLUGIN_ID,
                        ),
                        cwd,
                    )
                    .await;
                }
            }
        }
        reports.push(report);
    }
    reports
}

/// Whether an ai-memory-managed routing skill sits under `skills`.
fn managed_skill_installed(skills: &Path) -> bool {
    ai_memory_core::routing_skills::MANAGED_SKILLS
        .iter()
        .any(|skill| {
            std::fs::read_to_string(skills.join(skill.relative_path))
                .is_ok_and(|text| text.contains(ai_memory_core::routing_skills::MANAGED_MARKER))
        })
}

/// Whether the JSON MCP config at `path` registers an `ai-memory` server.
fn json_mcp_entry(path: &Path) -> bool {
    super::agent_plugins::read_json(path).is_some_and(|doc| {
        doc.get("mcpServers")
            .and_then(|s| s.get("ai-memory"))
            .is_some()
    })
}

/// The Claude Code user setting that keeps plugin hooks from running.
fn claude_hooks_disabled_by(settings: &Path) -> Option<&'static str> {
    let doc = super::agent_plugins::read_json(settings)?;
    let set = |key: &str| doc.get(key).and_then(serde_json::Value::as_bool) == Some(true);
    if set("disableAllHooks") {
        Some("disableAllHooks")
    } else if set("allowManagedHooksOnly") {
        Some("allowManagedHooksOnly")
    } else {
        None
    }
}

/// Claude Code events whose installed ai-memory handler carries no timeout.
///
/// `install-hooks` writes a per-event timeout (issue #2621). An install made
/// before that fix leaves every event on the harness's 600-second default,
/// which is invisible from inside the app: capture still works, just late.
/// Empty when the file is unreadable, holds no ai-memory hooks, or every
/// handler is already bounded.
fn claude_events_without_timeout(path: &Path) -> Vec<String> {
    let Some(doc) = super::agent_plugins::read_json(path) else {
        return Vec::new();
    };
    let Some(hooks) = doc.get("hooks").and_then(serde_json::Value::as_object) else {
        return Vec::new();
    };
    let mut unbounded = Vec::new();
    for (event, groups) in hooks {
        let Some(groups) = groups.as_array() else {
            continue;
        };
        let mut ours = false;
        let mut bounded = true;
        for group in groups {
            let Some(handlers) = group.get("hooks").and_then(serde_json::Value::as_array) else {
                continue;
            };
            for handler in handlers {
                if !super::install_hooks::is_ai_memory_hook_entry(handler) {
                    continue;
                }
                ours = true;
                if handler
                    .get("timeout")
                    .and_then(serde_json::Value::as_u64)
                    .is_none()
                {
                    bounded = false;
                }
            }
        }
        if ours && !bounded {
            unbounded.push(event.clone());
        }
    }
    unbounded.sort();
    unbounded.dedup();
    unbounded
}

/// Human lines for the installed plugins; empty without any.
fn render_plugins(i18n: &ai_memory_core::i18n::Localizer, plugins: &[PluginReport]) -> String {
    use super::agent_plugins::{PLUGIN_ID, PluginHarness};
    let mut out = String::new();
    for report in plugins {
        let plugin = &report.plugin;
        let agent = plugin.harness.agent();
        out.push_str(
            &i18n.format(
                "cli-doctor-plugin-plugin-id-for-agent",
                &[
                    ("value0", PLUGIN_ID.to_string()),
                    (
                        "value1",
                        plugin
                            .version
                            .as_deref()
                            .unwrap_or("(version unknown)")
                            .to_string(),
                    ),
                    ("value2", agent.to_string()),
                    (
                        "value3",
                        (if plugin.enabled {
                            "enabled"
                        } else {
                            "disabled"
                        })
                        .to_string(),
                    ),
                ],
            ),
        );
        if !plugin.enabled {
            continue;
        }
        if let Some(version) = plugin.version_skew() {
            out.push_str(&i18n.format("cli-doctor-the-agent-plugin-is-version-but-this-binary-is-run-ai-memory-upgrade-it-upda", &[("value0", agent.to_string()), ("value1", version.to_string()), ("value2", report.binary_version.to_string()), ("value3", agent.to_string())]));
        }
        if let Some(path) = &report.settings_hooks {
            let consequence = match plugin.harness {
                PluginHarness::ClaudeCode => {
                    "The settings hooks win and the plugin skips every event they deliver, so \
                     nothing is captured twice"
                }
                PluginHarness::Codex => "Codex runs both, so each event is captured twice",
            };
            out.push_str(&i18n.format("cli-doctor-agent-also-has-ai-memory-settings-file-hooks-in-consequence-keep-one-remove", &[("value0", agent.to_string()), ("value1", format!("{}", path.display())), ("value2", consequence.to_string()), ("value3", uninstall_line(plugin.harness).to_string())]));
            if !report.hooks_without_timeout.is_empty() {
                out.push_str(&i18n.format(
                    "cli-doctor-hook-events-have-no-bounded-timeout-in-value1-run-value2-to-add-one",
                    &[
                        ("value0", report.hooks_without_timeout.join(", ")),
                        ("value1", format!("{}", path.display())),
                        (
                            "value2",
                            format!(
                                "ai-memory install-hooks --agent {} --apply",
                                agent
                            ),
                        ),
                    ],
                ));
            }
        }
        if let Some(path) = &report.installed_skills {
            out.push_str(&i18n.format("cli-doctor-the-ai-memory-routing-skills-are-installed-in-as-well-as-in-the-plugin-so-ag", &[("value0", format!("{}", path.display())), ("value1", agent.to_string())]));
        }
        if let Some(path) = &report.settings_mcp {
            out.push_str(&i18n.format("cli-doctor-an-ai-memory-mcp-server-is-registered-in-as-well-as-by-the-plugin-so-agent-l", &[("value0", format!("{}", path.display())), ("value1", agent.to_string())]));
        }
        if let Some(setting) = report.hooks_disabled_by {
            out.push_str(&i18n.format("cli-doctor-setting-is-set-in-your-claude-code-settings-the-plugin-s-hooks-do-not-run-an", &[("value0", setting.to_string())]));
        }
        if let Some(trust) = &report.hook_trust
            && !trust.skipped.is_empty()
        {
            out.push_str(&i18n.format("cli-doctor-codex-skips-of-the-plugin-s-hooks-untrusted-or-modified-open-codex-run-hooks", &[("value0", format!("{}", trust.skipped.len()))]));
        }
    }
    out
}

fn uninstall_line(harness: super::agent_plugins::PluginHarness) -> String {
    let (program, args) = harness.uninstall_command();
    format!("{program} {}", args.join(" "))
}

/// Human lines for the spool, the server and the Codex hook trust; empty
/// when there is nothing to warn about.
fn render_capture_health(i18n: &ai_memory_core::i18n::Localizer, report: &DoctorReport) -> String {
    let mut out = String::new();
    if report.server_unreachable {
        out.push_str(&i18n.format(
            "cli-doctor-the-server-at-did-not-answer-hook-events-are-being-spooled-locally",
            &[("value0", report.server.to_string())],
        ));
    }
    let spool = &report.spool;
    if spool.at_capacity() {
        out.push_str(&i18n.format("cli-doctor-the-hook-spool-is-full-events-oldest-newly-captured-events-are-dropped-until", &[("value0", format!("{}", spool.pending)), ("value1", spool_age(spool.oldest_age_ms).to_string())]));
    } else if spool.pending > 0 {
        out.push_str(&i18n.format(
            "cli-doctor-hook-spool-event-s-waiting-for-the-server-oldest",
            &[
                ("value0", format!("{}", spool.pending)),
                ("value1", spool_age(spool.oldest_age_ms).to_string()),
            ],
        ));
    }
    if let Some(trust) = &report.codex_hooks
        && !trust.skipped.is_empty()
    {
        let skipped: Vec<String> = trust
            .skipped
            .iter()
            .map(|(event, status)| format!("{event} ({status})"))
            .collect();
        out.push_str(&i18n.format("cli-doctor-codex-skips-ai-memory-hook-s-codex-runs-a-hook-only-after-you-trust-it-and-a", &[("value0", format!("{}", trust.skipped.len())), ("value1", skipped.join(", ").to_string())]));
    }
    out
}

fn spool_age(age_ms: Option<u64>) -> String {
    let Some(ms) = age_ms else {
        return "n/a".to_owned();
    };
    let secs = ms / 1000;
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86_400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// Whether a directory's mode lets an account that does not own it write
/// there. `sticky_clears` is set for the parent directory, where the sticky
/// bit is the protection: it stops another account renaming an entry it does
/// not own, which is the parent's risk. Inside the data dir itself the bit
/// protects nothing, since the entries another account may write are ours.
fn directory_is_shared(mode: u32, sticky_clears: bool) -> bool {
    mode & 0o022 != 0 && !(sticky_clears && mode & 0o1000 != 0)
}

/// The data dir's own mode, or its parent's, when either lets another local
/// account write there; the data dir itself comes first, since it is the one
/// that exposes the spool directly. Windows reports no mode here: its access
/// control lists are not what these bits describe.
#[must_use]
fn shared_data_dir(data_dir: &Path) -> Option<SharedDataDir> {
    for (mode, path, sticky_clears) in data_dir_modes(data_dir) {
        if directory_is_shared(mode, sticky_clears) {
            return Some(SharedDataDir {
                path: path.display().to_string(),
                mode: format!("{mode:04o}"),
            });
        }
    }
    None
}

/// The data dir and its parent as `(mode, path, sticky_clears)`.
fn data_dir_modes(data_dir: &Path) -> Vec<(u32, PathBuf, bool)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let own = std::fs::metadata(data_dir).ok().map(|metadata| {
            (
                metadata.permissions().mode() & 0o7777,
                data_dir.to_path_buf(),
                false,
            )
        });
        let parent = data_dir
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .and_then(|parent| {
                std::fs::metadata(parent).ok().map(|metadata| {
                    (
                        metadata.permissions().mode() & 0o7777,
                        parent.to_path_buf(),
                        true,
                    )
                })
            });
        own.into_iter().chain(parent).collect()
    }
    #[cfg(not(unix))]
    {
        let _ = data_dir;
        Vec::new()
    }
}

fn render_project_coordinate(
    i18n: &ai_memory_core::i18n::Localizer,
    coordinate: &ProjectCoordinateReport,
) -> String {
    use std::fmt::Write as _;
    let mut output = String::new();
    match &coordinate.server {
        Some(server) => {
            let current = server.current_name.as_deref().unwrap_or("none");
            let _ = writeln!(
                output,
                "{}",
                i18n.format(
                    "cli-doctor-project-coordinate-requested-current",
                    &[
                        ("value0", format!("{}", server.status)),
                        ("value1", terminal_text(&server.requested_name)),
                        ("value2", terminal_text(current))
                    ]
                )
            );
            if server.rename_eligible {
                output.push_str(
                    &i18n.text(
                        "cli-doctor-an-authorized-write-can-promote-this-project-name-in-place",
                    ),
                );
            }
            if let Some(reason) = &server.collision_reason {
                let _ = writeln!(
                    output,
                    "{}",
                    crate::localization::format(
                        i18n,
                        "cli-doctor-collision-reason",
                        &[("value0", format!("{}", reason))]
                    )
                );
            }
        }
        None => {
            let _ = writeln!(
                output,
                "{}",
                crate::localization::format(
                    i18n,
                    "cli-doctor-project-coordinate-unavailable",
                    &[(
                        "value0",
                        coordinate
                            .server_problem
                            .as_deref()
                            .unwrap_or("unknown error")
                            .to_string()
                    )]
                )
            );
        }
    }
    let local = &coordinate.local;
    let _ = writeln!(
        output,
        "{}",
        i18n.format(
            "cli-doctor-local-scope-marker",
            &[
                ("value0", local.scope_source.to_string()),
                ("value1", local.marker_status.to_string())
            ]
        )
    );
    if let Some(source) = &local.identity_source {
        let _ = writeln!(
            output,
            "{}",
            i18n.format(
                "cli-doctor-repository-source-source-style",
                &[
                    ("value0", source.to_string()),
                    (
                        "value1",
                        local
                            .identity_style
                            .as_deref()
                            .unwrap_or(
                                ai_memory_core::repository_identity::IdentityStyle::Path.as_str()
                            )
                            .to_string()
                    )
                ]
            )
        );
    }
    if let Some(canonical) = &local.canonical_candidate {
        let _ = writeln!(
            output,
            "{}",
            i18n.format(
                "cli-doctor-canonical-candidate-canonical",
                &[("value0", canonical.to_string())]
            )
        );
    }
    if let Some(legacy) = &local.legacy_candidate {
        let _ = writeln!(
            output,
            "{}",
            i18n.format(
                "cli-doctor-legacy-candidate-legacy",
                &[("value0", legacy.to_string())]
            )
        );
    }
    for message in &local.messages {
        let _ = writeln!(
            output,
            "{}",
            i18n.format(
                "cli-doctor-marker-diagnostic-message",
                &[("value0", message.to_string())]
            )
        );
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn health_report(
        spool: super::super::hook_spool::SpoolHealth,
        server_unreachable: bool,
        codex_hooks: Option<super::super::codex_hook_trust::CodexHookTrust>,
    ) -> DoctorReport {
        DoctorReport {
            workspace: "ws".into(),
            project: "proj".into(),
            server: "http://192.0.2.1:49374".into(),
            since_days: 7,
            rows: Vec::new(),
            capture_coverage_problem: None,
            uncaptured: Vec::new(),
            marker_capture_problem: None,
            capture_owner_active: false,
            identity: None,
            auth_posture: None,
            project_coordinate: None,
            native_memory: Vec::new(),
            spool,
            data_dir_shared: None,
            server_unreachable,
            codex_hooks,
            agentmemory_residue: Vec::new(),
            plugins: Vec::new(),
            muse: None,
            hermes: Vec::new(),
            windows_logon: None,
        }
    }

    /// The logon-binary warning is a key of its own in doctor's JSON, and
    /// absent when there is nothing to report.
    #[test]
    fn doctor_json_carries_a_missing_logon_binary_only_when_there_is_one() {
        let quiet = health_report(
            super::super::hook_spool::SpoolHealth::default(),
            false,
            None,
        );
        let json = serde_json::to_value(&quiet).unwrap();
        assert!(json.get("windows_logon").is_none(), "{json}");

        let mut report = quiet;
        report.windows_logon = Some(super::super::user_service::MissingLogonBinary {
            classification: super::super::user_service::LOGON_BINARY_MISSING,
            executable: r"C:\bin\ai-memory.exe".into(),
            detail: "gone".into(),
            fix: "restore it",
        });
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            json["windows_logon"]["classification"],
            "logon_binary_missing"
        );
        assert_eq!(json["windows_logon"]["executable"], r"C:\bin\ai-memory.exe");
    }

    /// Doctor reads Muse's settings file: the wiring it finds, and the two
    /// shapes that break Muse (both server maps, no `schema_version`).
    #[test]
    fn doctor_reports_muse_wiring_and_breaking_shapes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        assert_eq!(muse_report(&path), None);
        assert_eq!(
            render_muse(&ai_memory_core::i18n::Localizer::default(), None),
            ""
        );

        std::fs::write(
            &path,
            r#"{"schema_version":1,"mcp_servers":{"ai-memory":{"transport":"stdio"}},"hooks":{"Stop":[{"matcher":"","hooks":[{"type":"command","command":"/usr/bin/ai-memory hook --event stop --agent muse --server-url http://127.0.0.1:49374"}]}]}}"#,
        )
        .unwrap();
        let wired = muse_report(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("\u{feff}{text}")).unwrap();
        assert_eq!(
            muse_report(&path).as_ref(),
            Some(&wired),
            "saved with a BOM"
        );
        assert!(wired.hooks_wired);
        assert_eq!(wired.mcp_entry, Some("mcp_servers"));
        assert!(!wired.conflicting_server_maps);
        assert!(!wired.schema_version_missing);
        let text = render_muse(&ai_memory_core::i18n::Localizer::default(), Some(&wired));
        assert!(text.contains("hooks wired"), "{text}");
        assert!(!text.contains('⚠'), "{text}");

        std::fs::write(&path, r#"{"mcpServers":{},"mcp_servers":{}}"#).unwrap();
        let broken = muse_report(&path).unwrap();
        assert!(!broken.hooks_wired);
        assert_eq!(broken.mcp_entry, None);
        assert!(broken.conflicting_server_maps);
        assert!(broken.schema_version_missing);
        let text = render_muse(&ai_memory_core::i18n::Localizer::default(), Some(&broken));
        assert!(text.contains("ignores every MCP server"), "{text}");
        assert!(text.contains("schema_version"), "{text}");
        assert!(text.contains("not wired"), "{text}");
    }

    /// Settings hooks written before per-event timeouts have none, and the
    /// harness default can hold a tool call for minutes (#2621). Only our
    /// entries count; a third-party handler without a timeout is its own
    /// decision, and a bounded entry is silent.
    #[test]
    fn doctor_reports_claude_hooks_without_a_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"hooks":{
                "PreToolUse":[{"matcher":"","hooks":[{"type":"command","command":"/bin/ai-memory hook --event pre-tool-use --agent claude-code --server-url http://h"}]}],
                "SessionEnd":[{"matcher":"","hooks":[{"type":"command","command":"/bin/ai-memory hook --event session-end --agent claude-code --server-url http://h","timeout":15}]}],
                "Stop":[{"matcher":"","hooks":[{"type":"command","command":"/bin/notify-send done"}]}]
            }}"#,
        )
        .unwrap();
        assert_eq!(
            claude_events_without_timeout(&path),
            vec!["PreToolUse".to_string()]
        );
        assert!(claude_events_without_timeout(&tmp.path().join("missing.json")).is_empty());
    }

    #[tokio::test]
    async fn claude_settings_with_bom_keep_hook_diagnostics() {
        use crate::commands::agent_plugins::test_support::install_claude_plugin;
        let home = tempfile::tempdir().unwrap();
        install_claude_plugin(home.path(), env!("CARGO_PKG_VERSION"), true);
        let path = home.path().join(".claude/settings.json");
        let settings = serde_json::json!({
            "enabledPlugins": {"ai-memory@ai-memory": true},
            "disableAllHooks": true,
            "hooks": {"Stop": [{"hooks": [{"type": "command",
                "command": "/bin/ai-memory hook --event stop --agent claude-code --server-url http://h"}]}]}
        });
        std::fs::write(&path, format!("\u{feff}{settings}")).unwrap();
        let mcp = home.path().join(".claude.json");
        std::fs::write(&mcp, "\u{feff}{\"mcpServers\":{\"ai-memory\":{}}}").unwrap();
        let reports = plugin_reports(home.path(), home.path(), &|_| None).await;
        assert_eq!(reports[0].hooks_disabled_by, Some("disableAllHooks"));
        assert_eq!(reports[0].settings_hooks.as_deref(), Some(path.as_path()));
        assert_eq!(reports[0].hooks_without_timeout, ["Stop"]);
        assert_eq!(reports[0].settings_mcp.as_deref(), Some(mcp.as_path()));
    }

    /// Doctor reports the plugin and every way the same harness is wired
    /// twice: settings hooks, installed skills, a second MCP entry, a setting
    /// that disables plugin hooks, and version skew. A plugin alone is quiet.
    #[tokio::test]
    async fn plugin_report_names_double_wiring_and_skew() {
        use crate::commands::agent_plugins::test_support::install_claude_plugin;
        let home = tempfile::tempdir().unwrap();
        let cwd = home.path().join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        let env = |_: &str| None;
        assert!(plugin_reports(home.path(), &cwd, &env).await.is_empty());

        install_claude_plugin(home.path(), env!("CARGO_PKG_VERSION"), true);
        let reports = plugin_reports(home.path(), &cwd, &env).await;
        assert_eq!(reports.len(), 1);
        let quiet = render_plugins(&ai_memory_core::i18n::Localizer::default(), &reports);
        assert!(quiet.contains("plugin: ai-memory@ai-memory"), "{quiet}");
        assert!(!quiet.contains('⚠'), "{quiet}");

        install_claude_plugin(home.path(), "0.0.1", true);
        let root = home.path().join(".claude");
        let settings = root.join("settings.json");
        let mut doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        doc["hooks"] = serde_json::json!({"Stop": [{"matcher": "", "hooks": [{"type": "command",
            "command": "/bin/ai-memory hook --event stop --agent claude-code --server-url http://h"}]}]});
        doc["disableAllHooks"] = true.into();
        std::fs::write(&settings, doc.to_string()).unwrap();
        let skill = &ai_memory_core::routing_skills::MANAGED_SKILLS[0];
        let skill_path = root.join("skills").join(skill.relative_path);
        std::fs::create_dir_all(skill_path.parent().unwrap()).unwrap();
        std::fs::write(&skill_path, skill.content).unwrap();
        std::fs::write(
            home.path().join(".claude.json"),
            r#"{"mcpServers":{"ai-memory":{"command":"ai-memory"}}}"#,
        )
        .unwrap();
        let reports = plugin_reports(home.path(), &cwd, &env).await;
        let report = &reports[0];
        assert_eq!(report.settings_hooks.as_deref(), Some(settings.as_path()));
        assert!(report.installed_skills.is_some());
        assert!(report.settings_mcp.is_some());
        assert_eq!(report.hooks_disabled_by, Some("disableAllHooks"));
        let out = render_plugins(&ai_memory_core::i18n::Localizer::default(), &reports);
        for needle in [
            "is 0.0.1 but this binary is",
            "settings-file hooks",
            "loads both copies",
            "lists the memory tools twice",
            "disableAllHooks is set",
        ] {
            assert!(out.contains(needle), "{needle}: {out}");
        }
        let json = serde_json::to_value(report).unwrap();
        assert_eq!(json["harness"], "claude-code");
        assert_eq!(json["version"], "0.0.1");
    }

    /// A dead server, a full spool and Codex hooks Codex skips are each silent
    /// today; doctor names every one, and stays quiet when all is well.
    #[test]
    fn capture_health_names_silent_failures() {
        use super::super::codex_hook_trust::CodexHookTrust;
        use super::super::hook_spool::SpoolHealth;
        let full = SpoolHealth {
            pending: 10_000,
            oldest_age_ms: Some(30 * 3600 * 1000),
            retries_total: 0,
            capacity: 10_000,
        };
        let skipped = CodexHookTrust {
            trusted: vec!["sessionStart".into()],
            skipped: vec![("stop".into(), "modified".into())],
        };
        let out = render_capture_health(
            &ai_memory_core::i18n::Localizer::default(),
            &health_report(full, true, Some(skipped)),
        );
        assert!(out.contains("did not answer"), "{out}");
        assert!(
            out.contains("spool is full (10000 events, oldest 1d)"),
            "{out}"
        );
        assert!(
            out.contains("Codex skips 1 ai-memory hook(s): stop (modified)"),
            "{out}"
        );

        let waiting = SpoolHealth {
            pending: 4,
            oldest_age_ms: Some(90_000),
            retries_total: 1,
            capacity: 10_000,
        };
        let out = render_capture_health(
            &ai_memory_core::i18n::Localizer::default(),
            &health_report(waiting, false, None),
        );
        assert_eq!(
            out,
            "  hook spool: 4 event(s) waiting for the server (oldest 1m).\n"
        );

        let trusted = CodexHookTrust {
            trusted: vec!["sessionStart".into()],
            skipped: Vec::new(),
        };
        let quiet = render_capture_health(
            &ai_memory_core::i18n::Localizer::default(),
            &health_report(SpoolHealth::default(), false, Some(trusted)),
        );
        assert_eq!(quiet, "");
    }

    /// Sticky only helps the parent, where it stops another account renaming
    /// an entry it does not own. A writable data dir is reported either way,
    /// because the entries another account may write there are ours.
    #[test]
    fn sticky_only_clears_a_shared_parent_not_the_data_dir() {
        for (mode, sticky_clears, shared) in [
            (0o700, false, false),
            (0o750, false, false),
            (0o755, false, false),
            (0o770, false, true),
            (0o707, false, true),
            (0o777, false, true),
            (0o1700, true, false),
            (0o1770, true, false),
            (0o1777, true, false),
            (0o1777, false, true),
            (0o1002, false, true),
        ] {
            assert_eq!(
                directory_is_shared(mode, sticky_clears),
                shared,
                "{mode:04o} sticky_clears={sticky_clears}"
            );
        }
    }

    /// A data dir an operator only has to chmod is reported; the owner-only
    /// default every install creates is not.
    #[cfg(unix)]
    #[test]
    fn a_shared_data_dir_is_reported_with_its_mode() {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        let parent = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let data = parent.path().join("ai-memory");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&data)
            .unwrap();
        assert_eq!(shared_data_dir(&data), None, "the install default");

        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o777)).unwrap();
        let shared = shared_data_dir(&data).expect("a world-writable data dir is reported");
        assert_eq!(shared.mode, "0777");
        assert!(shared.path.ends_with("ai-memory"), "{}", shared.path);

        // Owner-only again, but the parent now lets another account replace it.
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o770)).unwrap();
        let shared = shared_data_dir(&data).expect("a group-writable parent is reported");
        assert_eq!(shared.mode, "0770");
        assert_eq!(shared.path, parent.path().display().to_string());

        // A sticky parent stops the rename that the parent's mode would allow.
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o1777)).unwrap();
        assert_eq!(shared_data_dir(&data), None);
    }

    /// Nothing to report stays out of the JSON, like the logon warning.
    #[test]
    fn doctor_json_carries_a_shared_data_dir_only_when_there_is_one() {
        let quiet = health_report(
            super::super::hook_spool::SpoolHealth::default(),
            false,
            None,
        );
        let json = serde_json::to_value(&quiet).unwrap();
        assert!(json.get("data_dir_shared").is_none(), "{json}");

        let mut loud = health_report(
            super::super::hook_spool::SpoolHealth::default(),
            false,
            None,
        );
        loud.data_dir_shared = Some(SharedDataDir {
            path: "/tmp/ai-memory".into(),
            mode: "1777".into(),
        });
        let json = serde_json::to_value(&loud).unwrap();
        assert_eq!(json["data_dir_shared"]["mode"], "1777");
        assert_eq!(json["data_dir_shared"]["path"], "/tmp/ai-memory");
    }

    fn server_coordinate(
        status: ai_memory_store::ProjectCoordinateStatus,
        collision_reason: Option<ai_memory_store::ProjectCoordinateCollisionReason>,
    ) -> ai_memory_store::ProjectCoordinateDiagnostic {
        ai_memory_store::ProjectCoordinateDiagnostic {
            workspace: "default".into(),
            requested_name: "acme-api".into(),
            status,
            project_id: Some(ai_memory_core::ProjectId::new()),
            current_name: Some("api".into()),
            canonical_candidate: Some("acme-api".into()),
            legacy_candidate: Some("api".into()),
            identity_source: Some("git_remote".into()),
            identity_style: Some("path".into()),
            rename_eligible: collision_reason.is_none(),
            collision_reason,
            candidate_count: 1,
        }
    }

    #[test]
    fn project_coordinate_renders_promotion_and_cross_forge_fallback_concisely() {
        let local = super::super::hook_capture::RepositoryCoordinateEvidence {
            marker_status: "valid",
            scope_source: "marker_or_fallback",
            identity_source: Some("git_remote".into()),
            identity_style: Some("path".into()),
            canonical_candidate: Some("acme-api".into()),
            legacy_candidate: Some("api".into()),
            messages: Vec::new(),
        };
        let promotion = render_project_coordinate(
            &ai_memory_core::i18n::Localizer::default(),
            &ProjectCoordinateReport {
                local: local.clone(),
                server: Some(server_coordinate(
                    ai_memory_store::ProjectCoordinateStatus::CanonicalCompat,
                    None,
                )),
                server_problem: None,
            },
        );
        assert!(promotion.contains("canonical_compat"), "{promotion}");
        assert!(
            promotion.contains("promote this project name in place"),
            "{promotion}"
        );

        let collision = render_project_coordinate(
            &ai_memory_core::i18n::Localizer::default(),
            &ProjectCoordinateReport {
                local,
                server: Some(server_coordinate(
                    ai_memory_store::ProjectCoordinateStatus::Ambiguous,
                    Some(ai_memory_store::ProjectCoordinateCollisionReason::CrossForgeCollision),
                )),
                server_problem: None,
            },
        );
        assert!(collision.contains("cross_forge_collision"), "{collision}");
        assert!(
            !collision.contains("promote this project name"),
            "{collision}"
        );
    }

    #[test]
    fn local_coordinate_reports_marker_precedence_invalid_toml_and_no_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let nested = repo.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args(["-C"])
            .arg(&repo)
            .args([
                "remote",
                "add",
                "origin",
                "https://user:top-secret@example.test/acme/api.git",
            ])
            .status()
            .unwrap();
        std::fs::write(
            repo.join(".ai-memory.toml"),
            "workspace = \"marker-ws\"\nproject = \"marker-project\"\nidentity_style = \"path\"\n",
        )
        .unwrap();
        let marker = crate::marker::inspect_scope(
            &nested.to_string_lossy(),
            &crate::config::RuntimeEnv::default(),
        );
        let evidence = super::super::hook_capture::inspect_repository_coordinate(
            &nested.to_string_lossy(),
            &marker,
            Some("flag-ws"),
            Some("flag-project"),
        )
        .evidence;
        assert_eq!(evidence.marker_status, "valid");
        assert_eq!(evidence.scope_source, "cli");
        assert_eq!(evidence.identity_source.as_deref(), Some("git_remote"));
        assert_eq!(evidence.identity_style.as_deref(), Some("path"));
        assert!(evidence.messages.is_empty());
        let json = serde_json::to_string(&evidence).unwrap();
        assert!(!json.contains("top-secret"), "{json}");
        assert!(!json.contains("user@"), "{json}");

        std::fs::write(repo.join(".ai-memory.toml"), "identity_style = \"path\"\n").unwrap();
        let marker = crate::marker::inspect_scope(
            &nested.to_string_lossy(),
            &crate::config::RuntimeEnv::default(),
        );
        let remote = super::super::hook_capture::inspect_repository_coordinate(
            &nested.to_string_lossy(),
            &marker,
            Some("default"),
            Some("api"),
        )
        .evidence;
        assert_eq!(remote.identity_source.as_deref(), Some("git_remote"));
        assert_eq!(remote.identity_style.as_deref(), Some("path"));
        assert_eq!(remote.canonical_candidate.as_deref(), Some("acme-api"));
        let json = serde_json::to_string(&remote).unwrap();
        assert!(!json.contains("top-secret"), "{json}");
        assert!(!json.contains("user@"), "{json}");

        std::fs::write(
            repo.join(".ai-memory.toml"),
            "workspace = [\nsecret = \"top-secret\"\n",
        )
        .unwrap();
        let marker = crate::marker::inspect_scope(
            &nested.to_string_lossy(),
            &crate::config::RuntimeEnv::default(),
        );
        let invalid = super::super::hook_capture::inspect_repository_coordinate(
            &nested.to_string_lossy(),
            &marker,
            Some("default"),
            Some("repo"),
        )
        .evidence;
        assert_eq!(invalid.marker_status, "invalid");
        assert_eq!(
            invalid.messages,
            vec!["invalid marker TOML; marker routing was ignored"]
        );
        assert!(
            !serde_json::to_string(&invalid)
                .unwrap()
                .contains("top-secret")
        );
    }

    /// `/admin/project-coordinate` answers 400 for an identity it does not
    /// accept, and capture routes such a checkout by name, so the doctor must
    /// neither send it nor offer a path-style candidate built from it (#3147).
    #[test]
    fn coordinate_inspection_drops_a_remote_the_server_rejects() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("wiki");
        std::fs::create_dir_all(&repo).unwrap();
        if !std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .is_ok_and(|status| status.success())
        {
            return;
        }
        assert!(
            std::process::Command::new("git")
                .args(["remote", "add", "origin", "git@git.test:acme/my repo.git"])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(repo.join(".ai-memory.toml"), "identity_style = \"path\"\n").unwrap();
        let marker = crate::marker::inspect_scope(
            &repo.to_string_lossy(),
            &crate::config::RuntimeEnv::default(),
        );
        let inspection = super::super::hook_capture::inspect_repository_coordinate(
            &repo.to_string_lossy(),
            &marker,
            Some("default"),
            Some("wiki"),
        );
        assert!(inspection.repository.is_none());
        assert_eq!(inspection.evidence.identity_source, None);
        assert_eq!(inspection.evidence.canonical_candidate, None);
        assert_eq!(inspection.evidence.legacy_candidate, None);
        assert_eq!(
            inspection.dropped_remote_name.as_deref(),
            Some("acme-my-repo")
        );
        let message = super::dropped_remote_message(&inspection, "default", "wiki").unwrap();
        assert!(
            message.contains(
                "ai-memory merge-project --workspace default --from acme-my-repo --into wiki --confirm"
            ),
            "{message}"
        );
        assert_eq!(
            super::dropped_remote_message(&inspection, "default", "acme-my-repo"),
            None
        );
    }

    #[test]
    fn coordinate_server_errors_are_scrubbed_before_output() {
        let error = crate::http_client::server_response_error_for_test(
            reqwest::Method::GET,
            "/admin/project-coordinate",
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            "Bearer abcdefghijklmnopqrstuvwxyz".into(),
        );
        let problem = ai_memory_core::Sanitizer::builtin().scrub(&error.to_string());
        assert!(!problem.contains("abcdefghijklmnopqrstuvwxyz"), "{problem}");
        assert!(problem.contains("[REDACTED:bearer_token]"), "{problem}");
    }

    #[tokio::test]
    async fn identity_diagnostics_degrade_on_server_and_decode_errors() {
        for (status, body, available) in [
            (500, "unavailable", false),
            (403, "forbidden", false),
            (200, "<html>legacy SPA</html>", false),
            (404, "missing", false),
            (
                200,
                r#"{"version":"2.5.0","level":"anonymous","operator":null,"distinguishes_operators":false}"#,
                true,
            ),
        ] {
            let app = axum::Router::new().route(
                "/identity",
                axum::routing::get(move || async move {
                    (axum::http::StatusCode::from_u16(status).unwrap(), body)
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let ep = ServerEndpoint::from_pair(
                Some(format!("http://{}", listener.local_addr().unwrap())),
                None,
            );
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            assert_eq!(
                read_identity(&ep).await.is_some(),
                available,
                "status {status}"
            );
            task.abort();
        }
    }

    #[test]
    fn an_older_server_leaves_provenance_unknown() {
        let legacy: ByAgentResponse =
            serde_json::from_str(r#"{"by_agent":[{"agent":"codex","sessions":2}]}"#).unwrap();
        assert_eq!(legacy.by_agent[0].sessions, 2);
        assert_eq!(legacy.by_agent[0].mixed_capture_sessions, None);
        let current: ByAgentResponse = serde_json::from_str(
            r#"{"by_agent":[{"agent":"codex","sessions":2,"mixed_capture_sessions":1}]}"#,
        )
        .unwrap();
        assert_eq!(current.by_agent[0].mixed_capture_sessions, Some(1));
    }

    fn scan(agent: AgentKind, total: usize, recent: usize) -> LocalScan {
        LocalScan {
            agent,
            total,
            recent,
        }
    }

    fn captured(pairs: &[(&str, u64)]) -> BTreeMap<String, u64> {
        pairs.iter().map(|(a, n)| ((*a).to_string(), *n)).collect()
    }

    fn row<'a>(rows: &'a [CoverageRow], agent: &str) -> &'a CoverageRow {
        rows.iter()
            .find(|r| r.agent == agent)
            .unwrap_or_else(|| panic!("expected a row for {agent}; got {rows:?}"))
    }

    #[test]
    fn recent_local_with_zero_captured_is_the_only_flagged_case() {
        // Kimi ran here recently but nothing was captured — the F1 gap.
        let local = vec![scan(AgentKind::KimiCode, 2, 2)];
        let rows = build_rows(&local, &captured(&[]));
        let kimi = row(&rows, "kimi-code");
        assert_eq!(
            kimi.uncaptured,
            Some(true),
            "recent local + zero captured must warn"
        );
        assert_eq!(kimi.local_recent, 2);
        assert_eq!(kimi.captured, Some(0));
    }

    #[test]
    fn any_captured_session_clears_the_flag() {
        // One captured session proves the hook works even if local files differ
        // in count (resume reuse maps many local files to one server session).
        let local = vec![scan(AgentKind::ClaudeCode, 12, 4)];
        let rows = build_rows(&local, &captured(&[("claude-code", 3)]));
        assert_eq!(row(&rows, "claude-code").uncaptured, Some(false));
    }

    #[test]
    fn only_historical_local_sessions_do_not_warn() {
        // Local sessions exist but none are recent → not actionable.
        let local = vec![scan(AgentKind::Codex, 5, 0)];
        let rows = build_rows(&local, &captured(&[]));
        assert_eq!(row(&rows, "codex").uncaptured, Some(false));
    }

    #[test]
    fn kiro_v2_and_v3_local_counts_fold_under_one_agent_kind() {
        // Both Kiro engines map to AgentKind::KiroCli; their stores are
        // distinct but the server records one kind, so counts must sum.
        let local = vec![
            scan(AgentKind::KiroCli, 2, 1),
            scan(AgentKind::KiroCli, 3, 2),
        ];
        let rows = build_rows(&local, &captured(&[]));
        let kiro = row(&rows, "kiro-cli");
        assert_eq!(kiro.local_total, 5);
        assert_eq!(kiro.local_recent, 3);
        assert_eq!(kiro.uncaptured, Some(true));
    }

    #[test]
    fn captured_only_agent_is_shown_and_never_flagged() {
        // The server captured sessions for an agent we found no local store for
        // (e.g. it ran on another machine). Show it, but it is not a local gap.
        let rows = build_rows(&[], &captured(&[("gemini-cli", 4)]));
        let gemini = row(&rows, "gemini-cli");
        assert_eq!(gemini.local_total, 0);
        assert_eq!(gemini.captured, Some(4));
        assert_eq!(gemini.uncaptured, Some(false));
    }

    #[test]
    fn agents_with_neither_local_nor_captured_are_dropped() {
        let rows = build_rows(&[scan(AgentKind::Codex, 0, 0)], &captured(&[]));
        assert!(rows.is_empty(), "empty rows should not be listed: {rows:?}");
    }

    #[test]
    fn claude_code_uncaptured_hint_points_sdk_hosts_at_a_project_scope_install() {
        // #2670: when a Claude Code agent ran here but captured nothing, the
        // doctor hint names the SDK/ACP-host cause (`--setting-sources` without
        // `user`) and the project-scope install that fixes it.
        let i18n = ai_memory_core::i18n::Localizer::default();
        let hint = i18n.text(
            "cli-presentation-claude-code-uncaptured-may-be-an-sdk-or-acp-host-without-user-setting-sources",
        );
        assert!(
            hint.contains("--setting-sources"),
            "hint must name the launch-flag cause: {hint}"
        );
        assert!(
            hint.contains("--config-file") && hint.contains("settings.local.json"),
            "hint must name the project-scope install: {hint}"
        );
    }

    #[test]
    fn uncaptured_rows_sort_first() {
        let local = vec![
            scan(AgentKind::ClaudeCode, 3, 1),
            scan(AgentKind::KimiCode, 2, 2),
        ];
        let rows = build_rows(&local, &captured(&[("claude-code", 3)]));
        assert_eq!(
            rows[0].agent, "kimi-code",
            "the warning must lead: {rows:?}"
        );
        assert_eq!(rows[0].uncaptured, Some(true));
    }

    #[test]
    fn recent_cutoff_zero_means_everything_recent() {
        assert!(recent_cutoff(SystemTime::now(), 0).is_none());
        assert!(is_recent(SystemTime::UNIX_EPOCH, None));
    }

    #[test]
    fn recent_cutoff_excludes_old_sessions() {
        let now = SystemTime::now();
        let cutoff = recent_cutoff(now, 30);
        let old = now - Duration::from_secs(31 * 86_400);
        let fresh = now - Duration::from_secs(86_400);
        assert!(!is_recent(old, cutoff));
        assert!(is_recent(fresh, cutoff));
    }

    /// End-to-end proof that `scan_local` wires to the real workstream path
    /// encoder: a Claude Code transcript planted under the harness's actual
    /// `~/.claude/projects/<cwd-with-slashes-as-dashes>/` layout, with a header
    /// naming this cwd, must be detected as one local ClaudeCode session — and
    /// a foreign-cwd transcript must be ignored. This is the detector guard the
    /// pure verdict tests cannot give, since the encoding lives in the
    /// workstream crate.
    ///
    /// Unix-gated: the fixture plants a POSIX-encoded `~/.claude/projects/<cwd>`
    /// path, and cross-platform native-store path handling is owned and tested by
    /// `ai-memory-workstream`. The pure aggregation tests above run everywhere.
    #[cfg(unix)]
    #[tokio::test]
    async fn scan_local_detects_a_planted_claude_session_for_this_cwd() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let other_cwd = tempfile::tempdir().unwrap();

        let projects = home.path().join(".claude").join("projects");
        let encoded = cwd.path().to_string_lossy().replace('/', "-");
        let session_dir = projects.join(&encoded);
        std::fs::create_dir_all(&session_dir).unwrap();
        let header = serde_json::json!({
            "sessionId": "11111111-2222-3333-4444-555555555555",
            "cwd": cwd.path().to_string_lossy(),
        });
        std::fs::write(session_dir.join("sess.jsonl"), format!("{header}\n")).unwrap();

        // A transcript for a different cwd, planted under this cwd's encoded
        // directory, must not be miscounted — the header's cwd wins.
        let foreign = serde_json::json!({
            "sessionId": "99999999-8888-7777-6666-555555555555",
            "cwd": other_cwd.path().to_string_lossy(),
        });
        std::fs::write(session_dir.join("foreign.jsonl"), format!("{foreign}\n")).unwrap();

        let scans = scan_local_with(home.path(), cwd.path(), 0, |_| None).await;
        let claude = scans
            .iter()
            .find(|s| s.agent == AgentKind::ClaudeCode)
            .unwrap_or_else(|| panic!("expected a ClaudeCode scan; got {scans:?}"));
        assert_eq!(claude.total, 1, "only the matching-cwd session counts");
        assert_eq!(claude.recent, 1, "since_days 0 makes it recent");

        // And a project with no local stores yields no scans at all.
        let empty_home = tempfile::tempdir().unwrap();
        let none = scan_local_with(empty_home.path(), cwd.path(), 0, |_| None).await;
        assert!(none.is_empty(), "no stores should mean no scans: {none:?}");
    }

    /// `doctor` and `backfill` resolve a relocated store from the environment
    /// `Config::load` captured, never from the live one: a store moved by the
    /// passed `CLAUDE_CONFIG_DIR` is found, and with no relocation passed the
    /// contributor's own `CLAUDE_CONFIG_DIR` cannot move the lookup away from
    /// the fixture home.
    #[tokio::test]
    async fn session_store_lookups_read_the_captured_environment() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home");
        let cwd = root.join("repo");
        let store = root.join("relocated-claude");
        std::fs::create_dir_all(&cwd).unwrap();
        let session_dir = store
            .join("projects")
            .join(ai_memory_workstream::claude_project_dir_name(&cwd));
        std::fs::create_dir_all(&session_dir).unwrap();
        let session_id = "11111111-2222-4333-8444-555555555555";
        let header = serde_json::json!({"sessionId": session_id, "cwd": cwd});
        std::fs::write(session_dir.join("sess.jsonl"), format!("{header}\n")).unwrap();
        let captured =
            |name: &str| (name == "CLAUDE_CONFIG_DIR").then(|| store.clone().into_os_string());
        let nothing_captured = |_: &str| None;

        assert_eq!(
            relocated_session_dir(ManagedHarness::Claude, &home, &cwd, &captured),
            Some(store.join("projects"))
        );
        assert_eq!(
            super::super::backfill::import_session_dir(
                &home,
                &cwd,
                ManagedHarness::Claude,
                &captured
            ),
            Some(store.join("projects"))
        );
        assert_eq!(
            relocated_session_dir(ManagedHarness::Claude, &home, &cwd, &nothing_captured),
            None
        );

        let scans = scan_local(&home, &cwd, 0, &captured).await;
        let claude = scans
            .iter()
            .find(|scan| scan.agent == AgentKind::ClaudeCode)
            .unwrap_or_else(|| panic!("doctor must see the relocated store: {scans:?}"));
        assert_eq!(claude.total, 1);
        let (listed, _) =
            super::super::backfill::collect_local_sessions(&home, &cwd, None, &captured).await;
        assert!(
            listed
                .iter()
                .any(|session| session.harness == ManagedHarness::Claude
                    && session.native_session_id == session_id),
            "{listed:?}"
        );

        // Control: without the captured relocation the store is invisible.
        let unmoved = scan_local(&home, &cwd, 0, &nothing_captured).await;
        assert!(
            unmoved
                .iter()
                .all(|scan| scan.agent != AgentKind::ClaudeCode),
            "{unmoved:?}"
        );
    }

    /// `doctor` and `backfill` must find a Qwen Code store wherever `run`
    /// does: moved by `advanced.runtimeOutputDir` in the user settings, or by
    /// a `~`-relative `QWEN_HOME`. Neither is visible from the environment
    /// alone, so both need the launch roots.
    #[tokio::test]
    async fn qwen_store_relocations_reach_doctor_and_backfill() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home");
        let cwd = root.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let session_id = "129fb520-b2ec-4e15-abf0-5f066da4c94b";
        let plant = |store: &Path| {
            let chats = store.join("projects").join("fixture").join("chats");
            std::fs::create_dir_all(&chats).unwrap();
            let record = serde_json::json!({
                "uuid": "u1",
                "parentUuid": null,
                "sessionId": session_id,
                "timestamp": "2026-12-08T00:21:56.803Z",
                "cwd": cwd,
                "type": "user",
                "message": {"role": "user", "parts": [{"text": "hello"}]},
            });
            std::fs::write(
                chats.join(format!("{session_id}.jsonl")),
                format!("{record}\n"),
            )
            .unwrap();
        };
        // No machine-wide Qwen settings may leak into the fixture.
        let missing = root.join("no-system-settings.json");
        let base_env = vec![
            (
                "QWEN_CODE_SYSTEM_SETTINGS_PATH",
                missing.clone().into_os_string(),
            ),
            ("QWEN_CODE_SYSTEM_DEFAULTS_PATH", missing.into_os_string()),
        ];

        let settings_store = home.join("qwen-runtime");
        plant(&settings_store);
        std::fs::create_dir_all(home.join(".qwen")).unwrap();
        std::fs::write(
            home.join(".qwen/settings.json"),
            "{\n  // moved by the user\n  \"advanced\": {\"runtimeOutputDir\": \"~/qwen-runtime\"}\n}\n",
        )
        .unwrap();

        let mut qwen_home_env = base_env.clone();
        qwen_home_env.push(("QWEN_HOME", "~/relocated-qwen".into()));
        let qwen_home_store = home.join("relocated-qwen");

        for (vars, store) in [
            (&base_env, &settings_store),
            (&qwen_home_env, &qwen_home_store),
        ] {
            if store == &qwen_home_store {
                std::fs::remove_dir_all(&settings_store).unwrap();
                plant(&qwen_home_store);
            }
            let env = |name: &str| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.clone())
            };
            let session_dir_for = |harness| relocated_session_dir_at(harness, &home, &cwd, env);
            assert_eq!(
                session_dir_for(ManagedHarness::Qwen),
                Some(store.join("projects")),
                "the doctor/backfill lookup must resolve {}",
                store.display()
            );

            let scans = scan_local_with(&home, &cwd, 0, session_dir_for).await;
            let qwen = scans
                .iter()
                .find(|scan| scan.agent == AgentKind::QwenCode)
                .unwrap_or_else(|| panic!("doctor must see {}: {scans:?}", store.display()));
            assert_eq!(qwen.total, 1);

            let (listed, _) = super::super::backfill::collect_local_sessions_with(
                &home,
                &cwd,
                None,
                session_dir_for,
            )
            .await;
            assert!(
                listed
                    .iter()
                    .any(|s| s.harness == ManagedHarness::Qwen
                        && s.native_session_id == session_id),
                "backfill must list the session in {}",
                store.display()
            );

            // Control: the unmoved default store holds nothing for this checkout.
            let unmoved = scan_local_with(&home, &cwd, 0, |_| None).await;
            assert!(
                unmoved.iter().all(|scan| scan.agent != AgentKind::QwenCode),
                "{unmoved:?}"
            );
        }
    }

    /// Plants a Claude Code session (for `cwd`) with a sibling `memory/`
    /// directory under `home`, the fixture every `native_memory_reports`
    /// test below starts from.
    fn claude_memory_fixture(home: &Path, cwd: &Path) -> PathBuf {
        let project_dir = home.join(".claude/projects/fixture");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(
            project_dir.join("session.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "sessionId": "11111111-2222-3333-4444-555555555555",
                    "cwd": cwd.to_string_lossy(),
                })
            ),
        )
        .unwrap();
        let memory_dir = project_dir.join("memory");
        std::fs::create_dir_all(&memory_dir).unwrap();
        memory_dir
    }

    fn find_claude_report(reports: &[NativeMemoryReport]) -> &NativeMemoryReport {
        reports
            .iter()
            .find(|r| r.agent == "claude-code")
            .unwrap_or_else(|| panic!("expected a claude-code report; got {reports:?}"))
    }

    fn push_protobuf_varint(buf: &mut Vec<u8>, mut value: u64) {
        while value >= 0x80 {
            buf.push(((value & 0x7f) as u8) | 0x80);
            value >>= 7;
        }
        buf.push(value as u8);
    }

    fn push_protobuf_bytes(buf: &mut Vec<u8>, field: u64, bytes: &[u8]) {
        push_protobuf_varint(buf, (field << 3) | 2);
        push_protobuf_varint(buf, bytes.len() as u64);
        buf.extend_from_slice(bytes);
    }

    fn antigravity_metadata(uri: &str) -> Vec<u8> {
        let mut nested = Vec::new();
        push_protobuf_varint(&mut nested, 2 << 3);
        push_protobuf_varint(&mut nested, 7);
        push_protobuf_bytes(&mut nested, 1, uri.as_bytes());
        push_protobuf_bytes(&mut nested, 4, b"fixture-metadata");

        let mut outer = Vec::new();
        push_protobuf_bytes(&mut outer, 3, b"unrelated");
        push_protobuf_bytes(&mut outer, 1, &nested);
        push_protobuf_varint(&mut outer, 5 << 3);
        push_protobuf_varint(&mut outer, 1);
        outer
    }

    fn antigravity_memory_fixture(home: &Path, cwd: &Path) -> PathBuf {
        let root = home.join(".gemini/antigravity-cli/conversations");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("11111111-2222-3333-4444-555555555555.db");
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute(
                "CREATE TABLE trajectory_metadata_blob (id text DEFAULT \"main\", data blob, PRIMARY KEY (id))",
                [],
            )
            .unwrap();
        let uri = format!("file://{}", cwd.display());
        connection
            .execute(
                "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
                rusqlite::params![antigravity_metadata(&uri)],
            )
            .unwrap();
        let knowledge = home.join(".gemini/antigravity-cli/knowledge");
        std::fs::create_dir_all(&knowledge).unwrap();
        knowledge
    }

    fn find_antigravity_report(reports: &[NativeMemoryReport]) -> &NativeMemoryReport {
        reports
            .iter()
            .find(|r| r.agent == "antigravity-cli")
            .unwrap_or_else(|| panic!("expected an antigravity-cli report; got {reports:?}"))
    }

    #[test]
    fn native_memory_reports_is_not_excluded_without_a_marker() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let cwd = ai_memory_test_support::tempdir_outside_any_checkout();
        let memory_dir = claude_memory_fixture(home.path(), cwd.path());
        std::fs::write(memory_dir.join("fact.md"), "x").unwrap();

        let reports = native_memory_reports_with(home.path(), cwd.path(), |_, _| None);
        let claude = find_claude_report(&reports);
        assert_eq!(claude.status, "not excluded");
        assert_eq!(claude.file_count, 1);
    }

    #[test]
    fn native_memory_reports_is_excluded_when_the_marker_covers_it() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let cwd = ai_memory_test_support::tempdir_outside_any_checkout();
        let memory_dir = claude_memory_fixture(home.path(), cwd.path());
        std::fs::write(memory_dir.join("fact.md"), "x").unwrap();
        // An absolute pattern naming the fixture's own (fake) home, so this
        // does not depend on the real process `$HOME` the way a `~/...`
        // pattern would inside capture_policy's own home resolution.
        std::fs::write(
            cwd.path().join(".ai-memory.toml"),
            format!(
                "[capture]\nignore_paths = [{:?}]\n",
                format!("{}/.claude/projects/**", home.path().display())
            ),
        )
        .unwrap();

        let reports = native_memory_reports_with(home.path(), cwd.path(), |_, _| None);
        let claude = find_claude_report(&reports);
        assert_eq!(claude.status, "excluded");
    }

    #[test]
    fn marker_capture_problem_exposes_only_a_safe_classification() {
        let cwd = tempfile::tempdir().unwrap();
        let private_path = cwd.path().join("secret-project-name");
        std::fs::create_dir_all(&private_path).unwrap();
        std::fs::write(
            private_path.join(".ai-memory.toml"),
            "[capture] private-toml-sentinel\nignore_paths = [\"**\"]\n",
        )
        .unwrap();

        let problem =
            super::super::hook_capture::capture_config_problem(private_path.to_str().unwrap())
                .map(|_| MarkerCaptureProblem {
                    classification: "settings_marker_invalid",
                })
                .expect("invalid marker problem");
        let json = serde_json::to_string(&problem).unwrap();
        assert_eq!(json, r#"{"classification":"settings_marker_invalid"}"#);
        assert!(!json.contains(private_path.to_str().unwrap()));
        assert!(!json.contains("private-toml-sentinel"));
    }

    #[test]
    fn native_memory_reports_is_marker_invalid_for_a_broken_capture_table() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let cwd = ai_memory_test_support::tempdir_outside_any_checkout();
        claude_memory_fixture(home.path(), cwd.path());
        // The exact dropped-`#` shape found in practice: a stray token right
        // after a `[capture]` header.
        std::fs::write(
            cwd.path().join(".ai-memory.toml"),
            "[capture] this used to be a comment\nignore_paths = [\"**\"]\n",
        )
        .unwrap();

        let reports = native_memory_reports_with(home.path(), cwd.path(), |_, _| None);
        let claude = find_claude_report(&reports);
        assert_eq!(claude.status, "marker invalid");
    }

    #[test]
    fn native_memory_reports_file_count_ignores_subdirectories() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let cwd = ai_memory_test_support::tempdir_outside_any_checkout();
        let memory_dir = claude_memory_fixture(home.path(), cwd.path());
        std::fs::write(memory_dir.join("fact.md"), "x").unwrap();
        std::fs::create_dir_all(memory_dir.join("a-subdirectory")).unwrap();
        std::fs::write(memory_dir.join("a-subdirectory/nested.md"), "y").unwrap();

        let reports = native_memory_reports_with(home.path(), cwd.path(), |_, _| None);
        let claude = find_claude_report(&reports);
        assert_eq!(
            claude.file_count, 1,
            "the subdirectory itself must not be counted as a file"
        );
    }

    /// The bug found in review: Claude Code keys its auto-memory by
    /// repository root, so running `doctor` from a subdirectory (or a linked
    /// worktree) must still resolve the root's `memory/` store, not come up
    /// empty because the session was recorded for the root and not the
    /// subdirectory `doctor` happened to run from.
    #[test]
    fn native_memory_reports_resolves_a_subdirectory_to_the_repository_root() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(repo.path())
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            // No git binary in this environment: the repo-root resolution
            // falls back to the given cwd unchanged, so there is nothing
            // this test can distinguish here. Skip rather than fail.
            return;
        }
        let subdir = repo.path().join("sub/dir");
        std::fs::create_dir_all(&subdir).unwrap();
        // The session was recorded for the repository ROOT, as Claude Code
        // itself would record it -- not for the subdirectory.
        let memory_dir = claude_memory_fixture(home.path(), repo.path());
        std::fs::write(memory_dir.join("fact.md"), "x").unwrap();

        let reports = native_memory_reports_with(home.path(), &subdir, |_, _| None);
        let claude = find_claude_report(&reports);
        assert_eq!(claude.file_count, 1);
    }

    #[test]
    fn native_memory_reports_includes_antigravity_when_present() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let cwd = ai_memory_test_support::tempdir_outside_any_checkout();
        let knowledge = antigravity_memory_fixture(home.path(), cwd.path());
        std::fs::write(knowledge.join("fact.md"), "x").unwrap();

        let reports = native_memory_reports_with(home.path(), cwd.path(), |_, _| None);
        let ag = find_antigravity_report(&reports);
        assert_eq!(ag.status, "not excluded");
        assert_eq!(ag.file_count, 1);
    }

    #[test]
    fn native_memory_reports_antigravity_counts_nested_artifacts() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let cwd = ai_memory_test_support::tempdir_outside_any_checkout();
        let knowledge = antigravity_memory_fixture(home.path(), cwd.path());
        let item_dir = knowledge.join("item-1/artifacts");
        std::fs::create_dir_all(&item_dir).unwrap();
        std::fs::write(item_dir.join("summary.md"), "summary").unwrap();
        std::fs::write(knowledge.join("root-fact.md"), "fact").unwrap();

        let reports = native_memory_reports_with(home.path(), cwd.path(), |_, _| None);
        let ag = find_antigravity_report(&reports);
        assert_eq!(ag.file_count, 2);
    }

    #[test]
    fn native_memory_reports_antigravity_excluded_when_marker_covers_it() {
        let home = ai_memory_test_support::tempdir_outside_any_checkout();
        let cwd = ai_memory_test_support::tempdir_outside_any_checkout();
        let knowledge = antigravity_memory_fixture(home.path(), cwd.path());
        std::fs::write(knowledge.join("fact.md"), "x").unwrap();

        let pattern = format!(
            "{}/knowledge/**",
            home.path()
                .join(".gemini/antigravity-cli")
                .to_string_lossy()
                .replace('\\', "/")
        );
        std::fs::write(
            cwd.path().join(".ai-memory.toml"),
            format!("[capture]\nignore_paths = [\"{}\"]\n", pattern),
        )
        .unwrap();

        let reports = native_memory_reports_with(home.path(), cwd.path(), |_, _| None);
        let ag = find_antigravity_report(&reports);
        assert_eq!(ag.status, "excluded");
    }
}
