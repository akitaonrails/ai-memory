//! `ai-memory hook` — emit a single lifecycle event natively.
//!
//! Reads the event payload from stdin. Instead of POSTing synchronously on the
//! agent's hot path (which would block every tool call on the network and drop
//! events against a slow/remote server), the event is **spooled** locally — an
//! instant write. `session-start` performs a short, lock-aware synchronous
//! cleanup pass before fetching handoff context. `session-end` returns quickly:
//! after enqueue it spawns a detached `hook-drain` process, whose stdout/stderr
//! are redirected away from the agent, and that process drains under an
//! exclusive spool lock with a longer bounded budget. Zero, whose hook sandbox
//! kills detached children, drains in-process. Ephemeral workers can opt into
//! a shorter in-process drain at both turn and session end.
//!
//! See `docs/windows.md#native-hook-command-claude-code-on-windows`.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ai_memory_core::{AgentKind, ManagedRunId, SessionId, lower_hex};
use ai_memory_hooks::capture_policy::metadata_only_body;
use ai_memory_hooks::{
    CaptureDecision, CaptureDisposition, CaptureMode, CapturePolicy, CaptureSource, FILE_FIELD_KEY,
    FileSkip, FileTarget, GlobStep, GlobWalk, HookEvent, LookupLocation, PolicyState,
    absolute_tool_location_paths, capture_lookup_locations, file_field, file_target,
    glob_segment_matches, repository_admits_capture,
};
use ai_memory_llm::OidcToken;

use crate::cli::HookArgs;
use crate::config::{Config, RuntimeEnv};
use crate::server_profiles::{self, ProfileName, Route as HookRoute};

use sha2::{Digest as _, Sha256};

use super::hook_capture::{
    HookScope, attach_fingerprint_suffix_with_home, build_client, canonical_context,
    canonical_context_for_agent, capture_policy, extract_cwd, get_handoff, hook_scope,
    inbox_notice_query_suffix, marker_capture_policy, marker_query_suffix,
    marker_query_suffix_for_subagent_brief, marker_query_suffix_without_briefing,
    marker_requests_briefing, marker_requests_inbox_notice, marker_requests_subagent_briefing,
    marker_requests_workstream_attach_with_home, post_attach_poll, post_workstream_finish,
    resolve_cwd_with_fallbacks, url_encode,
};
use super::hook_drain_process;
use super::hook_spool;
use super::path_util::{create_private_dir, home_dir, strip_windows_verbatim_prefix};

// All drain/handoff timings default to the current short values and can be
// overridden by whole-minute env vars for very high-latency or large-backlog
// instances. Two kinds: per-request timeouts cap each individual POST / handoff
// GET; session-boundary budgets cap how long a boundary spends draining (so a
// boundary never hangs unbounded).
const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);
const DEFAULT_HANDOFF_TIMEOUT: Duration = Duration::from_secs(3);
const DEFAULT_START_BUDGET: Duration = Duration::from_secs(3);
const DEFAULT_BACKGROUND_DRAIN_BUDGET: Duration = Duration::from_secs(5 * 60);
/// The one direct delivery attempt for an event the spool could not take
/// (#2952): within the per-event hook budget (invariant #5).
const UNSPOOLED_DELIVERY_TIMEOUT: Duration = Duration::from_millis(200);
const MAX_OVERRIDE_MINUTES: u64 = 60;

const DRAIN_TIMEOUT_ENV: &str = "AI_MEMORY_HOOK_DRAIN_TIMEOUT_MINUTES";
const HANDOFF_TIMEOUT_ENV: &str = "AI_MEMORY_HOOK_HANDOFF_TIMEOUT_MINUTES";
const START_BUDGET_ENV: &str = "AI_MEMORY_HOOK_START_BUDGET_MINUTES";
const BACKGROUND_DRAIN_BUDGET_ENV: &str = "AI_MEMORY_HOOK_BACKGROUND_DRAIN_BUDGET_MINUTES";

const EPHEMERAL_DRAIN_ENV: &str = "AI_MEMORY_HOOK_EPHEMERAL_DRAIN";
const EPHEMERAL_DRAIN_BUDGET: Duration = Duration::from_millis(750);
const INCREMENTAL_THRESHOLD_ENV: &str = "AI_MEMORY_HOOK_INCREMENTAL_THRESHOLD";
const MANAGED_RUN_ENV: &str = "AI_MEMORY_RUN_ID";
/// How a launcher started this session (#2180). An orchestrator sets
/// `AI_MEMORY_SESSION_ORIGIN=automation` so the server can stamp the session
/// and the profile harvester can skip its prompts. Inherited execution
/// context, like `AI_MEMORY_RUN_ID`; only a recognised token is forwarded.
const SESSION_ORIGIN_ENV: &str = "AI_MEMORY_SESSION_ORIGIN";
/// Per-execution opt-out of the automatic handoff (#1951): a falsy value
/// (`off`, `0`, `false`, `no`) keeps this session from leaving a baton.
const AUTO_HANDOFF_ENV: &str = "AI_MEMORY_AUTO_HANDOFF";
/// Conversation lineage a launcher declares (#2702) when one folder hosts
/// several concurrent conversations. Inherited execution context, like
/// `AI_MEMORY_RUN_ID`; only a key `SessionLineage::parse` accepts is forwarded.
const LINEAGE_ENV: &str = "AI_MEMORY_LINEAGE";
/// Backlog size at which `post-tool-use` does a mid-session catch-up drain, so a
/// light session pays only a `read_dir`. Override via the env var above.
const DEFAULT_INCREMENTAL_THRESHOLD: usize = 32;
const MAX_BRIEFED_MARKERS: usize = 512;
/// Default budget, lock wait included, for Zero's in-process `session-end`
/// ([`in_process_drain_limits`]). Fixed rather than env-overridable:
/// together with [`IN_PROCESS_SESSION_END_DEADLINE`] it has to stay inside
/// Zero's 30-second hook timeout.
const IN_PROCESS_SESSION_END_DRAIN_BUDGET: Duration = Duration::from_secs(10);
/// Hard stop for that drain, the request in flight at the budget included.
const IN_PROCESS_SESSION_END_DEADLINE: Duration = Duration::from_secs(20);
// Zero kills a hook after 30 seconds; the hard stop must land first.
const _: () = assert!(
    IN_PROCESS_SESSION_END_DRAIN_BUDGET.as_secs() < IN_PROCESS_SESSION_END_DEADLINE.as_secs()
        && IN_PROCESS_SESSION_END_DEADLINE.as_secs() < 30
);

/// Per-event POST timeout during a drain. Env: `AI_MEMORY_HOOK_DRAIN_TIMEOUT_MINUTES`.
fn drain_event_timeout() -> Duration {
    drain_event_timeout_from(env_lookup)
}
/// Synchronous handoff GET timeout. Env: `AI_MEMORY_HOOK_HANDOFF_TIMEOUT_MINUTES`.
fn handoff_timeout() -> Duration {
    handoff_timeout_from(env_lookup)
}
/// Total budget for the `session-start` cleanup drain (kept tight so session
/// start stays snappy even when the server is down — leftovers wait). Env:
/// `AI_MEMORY_HOOK_START_BUDGET_MINUTES`.
fn start_drain_budget() -> Duration {
    start_drain_budget_from(env_lookup)
}
/// Total budget for detached background drains. Env:
/// `AI_MEMORY_HOOK_BACKGROUND_DRAIN_BUDGET_MINUTES`.
fn background_drain_budget() -> Duration {
    background_drain_budget_from(env_lookup)
}

fn drain_event_timeout_from(lookup: impl FnMut(&str) -> Option<String>) -> Duration {
    env_minutes(DRAIN_TIMEOUT_ENV, DEFAULT_DRAIN_TIMEOUT, lookup)
}

fn handoff_timeout_from(lookup: impl FnMut(&str) -> Option<String>) -> Duration {
    env_minutes(HANDOFF_TIMEOUT_ENV, DEFAULT_HANDOFF_TIMEOUT, lookup)
}

fn start_drain_budget_from(lookup: impl FnMut(&str) -> Option<String>) -> Duration {
    env_minutes(START_BUDGET_ENV, DEFAULT_START_BUDGET, lookup)
}

fn background_drain_budget_from(lookup: impl FnMut(&str) -> Option<String>) -> Duration {
    env_minutes(
        BACKGROUND_DRAIN_BUDGET_ENV,
        DEFAULT_BACKGROUND_DRAIN_BUDGET,
        lookup,
    )
}

/// Backlog size at which `post-tool-use` triggers a mid-session catch-up drain.
/// Env: `AI_MEMORY_HOOK_INCREMENTAL_THRESHOLD` (positive integer).
fn incremental_drain_threshold(runtime_env: &RuntimeEnv) -> usize {
    incremental_drain_threshold_from(|name| {
        runtime_env
            .var_os(name)
            .map(|value| value.to_string_lossy().into_owned())
    })
}

fn incremental_drain_threshold_from(mut lookup: impl FnMut(&str) -> Option<String>) -> usize {
    lookup(INCREMENTAL_THRESHOLD_ENV)
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_INCREMENTAL_THRESHOLD)
}

/// Whether to run a mid-session catch-up drain for this event: only
/// `post-tool-use` (the highest-frequency event) and only once the spool backlog
/// has crossed `threshold`. Boundaries run their own cleanup/background drains,
/// so a light session never drains mid-session.
fn should_incremental_drain(event: &str, spool_len: usize, threshold: usize) -> bool {
    event == "post-tool-use" && spool_len >= threshold
}

fn spawn_background_drainer(data_dir: &Path, live_token: Option<&str>) -> std::io::Result<()> {
    hook_drain_process::spawn(data_dir, live_token)
}

fn should_spawn_background_drainer(event: &str) -> bool {
    matches!(event, "session-end" | "stop" | "pre-compact")
}

/// Junie's home from the captured environment: `JUNIE_HOME`, else
/// `~/.junie`.
fn junie_home(runtime_env: &RuntimeEnv, home: Option<&Path>) -> Option<PathBuf> {
    super::path_util::agent_config_home(runtime_env.var_os("JUNIE_HOME"))
        .or_else(|| home.map(|home| home.join(".junie")))
}

/// The Codex rollout this hook event belongs to: the regular file the payload
/// names, so the live batch and the session totals read the same copy, else
/// the session's rollout under the Codex home of the captured environment.
/// Only token counts and the model name are read from it, within a bounded
/// tail.
fn codex_rollout(
    json: &serde_json::Value,
    session_id: Option<&str>,
    runtime_env: &RuntimeEnv,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let reported = ["transcript_path", "rollout_path"]
        .into_iter()
        .filter_map(|field| json.get(field)?.as_str())
        .find(|path| !path.is_empty())
        .map(PathBuf::from);
    // `is_file` also refuses a FIFO or device that would block the read.
    if let Some(path) = reported.filter(|path| path.is_file()) {
        return Some(path);
    }
    let codex_home = runtime_env
        .var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| home.map(|home| home.join(".codex")))?;
    super::session_usage::locate_codex_rollout(&codex_home, session_id?)
}

/// Best-effort: compute this session's cumulative token usage from the
/// harness's own transcript, for the agents that have a known transcript
/// format (see `session_usage`). Every failure path — an unsupported agent,
/// a payload missing the field this agent needs, an unreadable or
/// unparseable transcript — returns `None` rather than a zeroed report;
/// callers must never treat `None` as "zero usage".
fn compute_session_usage(
    agent_kind: AgentKind,
    json: &serde_json::Value,
    session_id: Option<&str>,
    runtime_env: &RuntimeEnv,
    home: Option<&Path>,
    data_dir: &Path,
) -> Option<super::session_usage::SessionUsage> {
    match agent_kind {
        AgentKind::ClaudeCode => {
            let path = json
                .get("transcript_path")
                .and_then(serde_json::Value::as_str)?;
            super::session_usage::extract_claude_code_usage(Path::new(path))
        }
        AgentKind::Codex => {
            session_id?;
            // Use the live batch's rollout even if its tail has no usage
            // record. A different copy can have the same session ID.
            let rollout = codex_rollout(json, session_id, runtime_env, home)?;
            super::session_usage::extract_codex_usage(&rollout)
        }
        AgentKind::AntigravityCli => {
            let session_id = session_id?;
            super::session_usage::read_antigravity_usage(data_dir, session_id)
        }
        AgentKind::Junie => {
            let session_id = session_id?;
            let junie_home = junie_home(runtime_env, home)?;
            let events = super::session_usage::locate_junie_events(&junie_home, session_id)?;
            super::session_usage::extract_junie_usage(&events)
        }
        _ => None,
    }
}

fn compute_live_calls(
    agent: AgentKind,
    json: &serde_json::Value,
    session_id: Option<&str>,
    runtime_env: &RuntimeEnv,
    home: Option<&Path>,
    data_dir: &Path,
    routing_key: &str,
) -> Option<super::session_usage::LiveCallBatch> {
    let path = match agent {
        AgentKind::ClaudeCode => json
            .get("transcript_path")
            .and_then(|v| v.as_str())
            .map(PathBuf::from),
        AgentKind::Codex => codex_rollout(json, session_id, runtime_env, home),
        _ => None,
    }?;
    let batch = super::session_usage::extract_live_calls(&path, agent, data_dir, routing_key)?;
    // Claude Code subagents write their own transcripts. Their responses ride
    // only on the main conversation's events: `drop_subagent_captures` drops
    // an event that carries `agent_id` (the router's `body_is_subagent`),
    // usage included, after its cursor has moved. `agent_type` alone is a
    // `claude --agent` main session, whose events keep them.
    let subagent_event = json
        .get("agent_id")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|id| !id.trim().is_empty());
    if agent == AgentKind::ClaudeCode && !subagent_event {
        return Some(batch.with_claude_subagents(&path, data_dir, routing_key));
    }
    Some(batch)
}

/// A stale interrupted-session candidate found in the session-start handoff
/// text, eligible for a best-effort backfill-close.
struct BackfillCandidate {
    session_id: String,
    agent_kind: AgentKind,
    cwd: Option<String>,
}

/// Parse and strip the backfill marker embedded by the server (see
/// `ai_memory_hooks::BACKFILL_MARKER_PREFIX` / `render_backfill_marker`)
/// from fetched handoff text. Returns the candidate (if any) plus the text
/// with the marker line removed — the receiving agent must never see raw
/// protocol metadata in its injected context. The server already escapes
/// any occurrence of the marker prefix inside untrusted observation
/// content, so the first matching line is always the trusted one.
fn extract_backfill_marker(handoff: &str) -> (Option<BackfillCandidate>, String) {
    let Some(marker_line) = handoff
        .lines()
        .find(|line| line.starts_with(ai_memory_hooks::BACKFILL_MARKER_PREFIX))
    else {
        return (None, handoff.to_owned());
    };
    let stripped = handoff
        .lines()
        .filter(|line| *line != marker_line)
        .collect::<Vec<_>>()
        .join("\n");
    (parse_backfill_marker(marker_line), stripped)
}

fn parse_backfill_marker(line: &str) -> Option<BackfillCandidate> {
    use base64::Engine as _;
    let inner = line
        .trim()
        .strip_prefix(ai_memory_hooks::BACKFILL_MARKER_PREFIX)?
        .trim_end()
        .strip_suffix("-->")?
        .trim();
    let mut session_id = None;
    let mut agent_kind = None;
    let mut cwd = None;
    for field in inner.split_whitespace() {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        match key {
            "session_id" if !value.is_empty() => session_id = Some(value.to_owned()),
            "agent_kind" if !value.is_empty() => agent_kind = Some(AgentKind::from_wire(value)),
            "cwd" if !value.is_empty() => {
                cwd = base64::engine::general_purpose::STANDARD
                    .decode(value)
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok());
            }
            _ => {}
        }
    }
    Some(BackfillCandidate {
        session_id: session_id?,
        agent_kind: agent_kind?,
        cwd,
    })
}

/// Best-effort: locate and extract token usage for a session other than the
/// current one (the old, abandoned session named by a backfill marker).
/// Mirrors [`compute_session_usage`], but locates the transcript file
/// independently instead of reading a `transcript_path` the current
/// event's own payload provided — that field only ever describes the
/// current session.
fn compute_backfill_usage(
    agent_kind: AgentKind,
    old_session_id: &str,
    old_cwd: Option<&str>,
    runtime_env: &RuntimeEnv,
    home: Option<&Path>,
    data_dir: &Path,
) -> Option<super::session_usage::SessionUsage> {
    match agent_kind {
        AgentKind::ClaudeCode => {
            let cwd = old_cwd?;
            let claude_config_dir =
                super::path_util::claude_config_dir(runtime_env.var_os("CLAUDE_CONFIG_DIR"))
                    .or_else(|| home.map(|home| home.join(".claude")))?;
            let path = super::session_usage::locate_claude_code_transcript(
                &claude_config_dir,
                cwd,
                old_session_id,
            )?;
            super::session_usage::extract_claude_code_usage(&path)
        }
        AgentKind::Codex => {
            let codex_home = runtime_env
                .var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| home.map(|home| home.join(".codex")))?;
            let rollout = super::session_usage::locate_codex_rollout(&codex_home, old_session_id)?;
            super::session_usage::extract_codex_usage(&rollout)
        }
        AgentKind::AntigravityCli => {
            super::session_usage::read_antigravity_usage(data_dir, old_session_id)
        }
        AgentKind::Junie => {
            let junie_home = junie_home(runtime_env, home)?;
            let events = super::session_usage::locate_junie_events(&junie_home, old_session_id)?;
            super::session_usage::extract_junie_usage(&events)
        }
        _ => None,
    }
}

/// Best-effort client-side half of close-on-continuation:
/// given a backfill candidate named by the server, try to compute the old
/// session's usage locally, then enqueue a normal synthetic `session-end`
/// for it through the existing spool — reusing the server's ordinary
/// session-end admission and consolidation path (safe even if the old
/// session turns out to still be live: `SessionEndDisposition::
/// ReEndWithNewWork` already re-runs the full end path when more
/// observations arrive after an early close). Every failure is logged and
/// swallowed; this must never delay or fail the real session-start hook.
fn dispatch_backfill_close(
    candidate: &BackfillCandidate,
    runtime_env: &RuntimeEnv,
    home: Option<&Path>,
    dd: &Path,
    server_url: &str,
    auth_token: Option<&str>,
    oidc_present: bool,
) {
    let usage = compute_backfill_usage(
        candidate.agent_kind,
        &candidate.session_id,
        candidate.cwd.as_deref(),
        runtime_env,
        home,
        dd,
    );
    let mut body = serde_json::json!({});
    if let Some(usage) = &usage {
        body["_ai_memory_usage"] = serde_json::json!({
            "input_tokens": usage.input_tokens,
            "output_tokens": usage.output_tokens,
            "cache_write_tokens": usage.cache_write_tokens,
            "cache_read_tokens": usage.cache_read_tokens,
            "model": usage.model,
        });
    }
    let Ok(payload) = serde_json::to_string(&body) else {
        eprintln!(
            "{}",
            crate::localization::process_diagnostic(
                "ai-memory hook warning: could not serialize backfill-close body; skipped"
            )
        );
        return;
    };
    let cwd_qs = candidate
        .cwd
        .as_deref()
        .filter(|cwd| !cwd.is_empty())
        .map_or_else(String::new, |cwd| format!("&cwd={}", url_encode(cwd)));
    let base = server_url.trim_end_matches('/');
    let event_url = hook_url(
        base,
        &format!(
            "/hook?event=session-end&agent={agent}&session_id={session_id}{cwd_qs}",
            agent = candidate.agent_kind.as_str(),
            session_id = url_encode(&candidate.session_id),
        ),
    );
    let spool = hook_spool::spool_dir(dd);
    let entry = hook_spool::entry_for(event_url, payload, auth_token, oidc_present);
    if let Err(e) = hook_spool::enqueue_with_config(&spool, &entry, None) {
        eprintln!(
            "{}",
            crate::localization::process_diagnostic(&format!(
                "ai-memory hook warning: failed to spool backfill-close event: {e}"
            ))
        );
    }
}

struct DrainLimits {
    per_event_timeout: Duration,
    budget: Duration,
    deadline: Duration,
}

fn in_process_drain_limits(
    agent: AgentKind,
    event: HookEvent,
    runtime_env: &RuntimeEnv,
) -> Option<DrainLimits> {
    if matches!(event, HookEvent::Stop | HookEvent::SessionEnd)
        && runtime_env
            .var_os(EPHEMERAL_DRAIN_ENV)
            .is_some_and(|v| v == "1")
    {
        return Some(DrainLimits {
            per_event_timeout: EPHEMERAL_DRAIN_BUDGET,
            budget: EPHEMERAL_DRAIN_BUDGET,
            deadline: EPHEMERAL_DRAIN_BUDGET,
        });
    }
    // Zero's --die-with-parent sandbox kills detached drainers (#1172).
    (agent == AgentKind::Zero && event == HookEvent::SessionEnd).then(|| DrainLimits {
        per_event_timeout: drain_event_timeout_from(|key| {
            runtime_env.var_os(key).and_then(|v| v.into_string().ok())
        })
        .min(IN_PROCESS_SESSION_END_DRAIN_BUDGET),
        budget: IN_PROCESS_SESSION_END_DRAIN_BUDGET,
        deadline: IN_PROCESS_SESSION_END_DEADLINE,
    })
}

async fn drain_boundary_in_process(
    spool: &Path,
    data_dir: &Path,
    live_token: Option<&str>,
    max_attempts: hook_spool::MaxAttempts,
    limits: DrainLimits,
) {
    let drain = hook_spool::drain_exclusive_within_budget_with_live_token(
        spool,
        data_dir,
        limits.budget,
        limits.per_event_timeout,
        live_token,
        max_attempts,
    );
    // The budget stops new requests; this also stops one already in flight
    // (an old server's per-event fallback, a token refresh). Cancelling only
    // at an await point leaves every spool file whole: at worst an accepted
    // event is re-sent and the server's ingest key skips it.
    let _ = tokio::time::timeout(limits.deadline, drain).await;
}

fn session_id_state_path(data_dir: &Path, agent: AgentKind) -> PathBuf {
    data_dir
        .join("hook-state")
        .join(format!("{}-session-id", agent.as_str()))
}

fn read_session_id(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn stored_session_id(data_dir: &Path, agent: AgentKind) -> Option<String> {
    let path = session_id_state_path(data_dir, agent);
    let id = read_session_id(&path)?;
    let retired = read_session_id(&path.with_extension("retired"));
    (retired.as_deref() != Some(id.as_str())).then_some(id)
}

fn store_session_id(data_dir: &Path, agent: AgentKind, session_id: &str) {
    let path = session_id_state_path(data_dir, agent);
    if let Some(parent) = path.parent() {
        let _ = create_private_dir(parent);
    }
    let _ = ai_memory_wiki::write_atomic(&path, format!("{session_id}\n").as_bytes());
}

pub(crate) fn clear_session_id(data_dir: &Path, agent: AgentKind) {
    let _ = fs::remove_file(session_id_state_path(data_dir, agent));
}

pub(crate) fn clear_matching_session_id(data_dir: &Path, agent: AgentKind, session_id: &str) {
    if !agent_needs_session_id_state(agent) {
        return;
    }
    let path = session_id_state_path(data_dir, agent);
    // Only finalizers take this lock. A hook can publish a new ID while a
    // finalizer is recording an acknowledged end for the previous one.
    // Ordering finalizers prevents an older end from replacing a newer
    // retirement record.
    let Ok(lock) = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("retire.lock"))
    else {
        return;
    };
    if fs2::FileExt::lock_exclusive(&lock).is_ok()
        && stored_session_id(data_dir, agent).as_deref() == Some(session_id)
    {
        // Record the ID instead of unlinking the slot, which may now hold a
        // different session. Keeping one retired ID bounds the on-disk state.
        let _ =
            ai_memory_wiki::write_atomic(&path.with_extension("retired"), session_id.as_bytes());
    }
}

/// `<data_dir>/briefed/<key>` — records that the compiled project brief
/// (`[briefing] inject_on_session_start`) was already delivered for this
/// session by the user-prompt handoff path. kimi-code discards SessionStart
/// hook stdout, so the brief rides the FIRST user prompt of the session
/// (parity with Claude's once-per-SessionStart brief); the marker keeps
/// later prompts from re-requesting it. Keyed by the payload's canonical
/// session id when Kimi supplies one; payloads without one fall back to a
/// stable hash of agent+cwd so a session-less agent still briefs once per
/// checkout. The key is sanitized to a safe file name.
fn briefed_marker_path(
    data_dir: &Path,
    agent: &str,
    session_id: Option<&str>,
    cwd: Option<&str>,
) -> PathBuf {
    data_dir
        .join("briefed")
        .join(briefed_session_key(agent, session_id, cwd))
}

/// The per-session key the `briefed`, `inbox-notice` and sibling state files
/// share: the payload's canonical session id when the harness supplies one,
/// else a stable hash of agent+cwd so a session-less agent still gets
/// once-per-checkout behavior. Sanitized to a safe file name.
fn briefed_session_key(agent: &str, session_id: Option<&str>, cwd: Option<&str>) -> String {
    session_id.map_or_else(
        || {
            lower_hex(Sha256::digest(
                format!("{agent}\n{}", cwd.unwrap_or_default()).as_bytes(),
            ))
        },
        sanitize_briefed_key,
    )
}

/// The once-per-session profile-digest marker beside a brief marker: same
/// key, `profile-` prefix, so the two gates never share a file. The shell and
/// PowerShell hooks name it the same way.
fn profile_digest_marker_path(brief_marker: PathBuf) -> PathBuf {
    let name = brief_marker
        .file_name()
        .map(|name| format!("profile-{}", name.to_string_lossy()))
        .unwrap_or_else(|| "profile-".to_owned());
    brief_marker.with_file_name(name)
}

fn sanitize_briefed_key(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `<data_dir>/project-brief/<key>` — the routing query of the last cwd this
/// session sent for its mid-session project brief (#2103), keyed like the
/// briefed markers. Session start records the starting query, so a prompt that
/// stays in the starting project asks nothing, and a later prompt asks only
/// when the marker routing changed. Bounded; losing it costs one extra
/// request, which the server answers once per project per session anyway.
fn project_brief_state_path(
    data_dir: &Path,
    agent: &str,
    session_id: Option<&str>,
    cwd: Option<&str>,
) -> PathBuf {
    data_dir
        .join("project-brief")
        .join(briefed_session_key(agent, session_id, cwd))
}

const PROJECT_BRIEF_STATE_MAX_BYTES: usize = 2048;

fn project_brief_state_matches(path: &Path, routing_qs: &str) -> bool {
    fs::read_to_string(path).is_ok_and(|seen| seen == routing_qs)
}

fn record_project_brief_state(path: &Path, routing_qs: &str) {
    let Some(parent) = path.parent() else {
        return;
    };
    if routing_qs.len() > PROJECT_BRIEF_STATE_MAX_BYTES || create_private_dir(parent).is_err() {
        return;
    }
    let _ = fs::write(path, routing_qs);
}

/// `<data_dir>/inbox-notice/<key>` — the last mid-session inbox notice this
/// session was shown (#1942), keyed like the briefed markers (native session
/// id when the payload carries one, else a stable hash of agent+cwd, so a
/// session-less checkout still deduplicates per checkout). Holds the notice
/// text itself, bounded by [`INBOX_NOTICE_STATE_MAX_BYTES`]: text equality is
/// count equality plus the inbox's own names, so a change in either re-notifies.
fn inbox_notice_state_path(
    data_dir: &Path,
    agent: &str,
    session_id: Option<&str>,
    cwd: Option<&str>,
) -> PathBuf {
    data_dir
        .join("inbox-notice")
        .join(briefed_session_key(agent, session_id, cwd))
}

/// The storage bound for a dedup state file. The notice is a fixed scaffold
/// around a count and two names, always far below this; the cap only stops a
/// hostile server from parking unbounded text on disk through this path.
const INBOX_NOTICE_STATE_MAX_BYTES: usize = 1024;

fn inbox_notice_already_shown(path: &Path, notice: &str) -> bool {
    fs::read_to_string(path).is_ok_and(|shown| shown == notice)
}

/// Best-effort dedup write with bounded retention: on failure the worst case
/// is the same notice re-delivered on the next prompt, which is acceptable.
fn mark_inbox_notice_shown(path: &Path, notice: &str) {
    let Some(parent) = path.parent() else {
        return;
    };
    if create_private_dir(parent).is_err() {
        return;
    }
    let bounded = &notice.as_bytes()[..notice.len().min(INBOX_NOTICE_STATE_MAX_BYTES)];
    if fs::write(path, bounded).is_err() {
        return;
    }
    prune_to_newest_files(parent, path, MAX_BRIEFED_MARKERS);
}

/// `<data_dir>/attach-superseded/<key>` — one-shot marker recording that this
/// native session has already been told its idle hook-attached workstream moved
/// to another session (#2113).
fn attach_superseded_state_path(
    data_dir: &Path,
    agent: &str,
    session_id: &str,
    workstream_id: ai_memory_core::WorkstreamId,
) -> PathBuf {
    data_dir.join("attach-superseded").join(format!(
        "{}-{workstream_id}",
        briefed_session_key(agent, Some(session_id), None)
    ))
}

fn mark_attach_superseded_shown(path: &Path) {
    let Some(parent) = path.parent() else {
        return;
    };
    if create_private_dir(parent).is_err() || fs::write(path, b"1").is_err() {
        return;
    }
    prune_to_newest_files(parent, path, MAX_BRIEFED_MARKERS);
}

fn claude_attach_session_dir(
    runtime_env: &RuntimeEnv,
    json: &serde_json::Value,
    session_id: &str,
) -> Option<PathBuf> {
    if let Some(config_dir) = runtime_env
        .var_os("CLAUDE_CONFIG_DIR")
        .filter(|value| !value.is_empty())
    {
        return Some(PathBuf::from(config_dir).join("projects"));
    }
    let transcript_path = json.get("transcript_path")?.as_str()?;
    let path = Path::new(transcript_path);
    let expected_name = format!("{session_id}.jsonl");
    if path.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str()) {
        return None;
    }
    path.parent().and_then(Path::parent).map(Path::to_path_buf)
}

const ATTACH_BATCH_EVENTS: usize = 512;
const ATTACH_BATCH_BYTES: usize = 4 * 1024 * 1024;

fn attach_event_batches(
    events: Vec<ai_memory_core::NewWorkstreamEvent>,
) -> Vec<Vec<ai_memory_core::NewWorkstreamEvent>> {
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut bytes = 0_usize;
    for event in events {
        let event_bytes = serde_json::to_vec(&event).map_or(ATTACH_BATCH_BYTES, |raw| raw.len());
        if !batch.is_empty()
            && (batch.len() >= ATTACH_BATCH_EVENTS
                || bytes.saturating_add(event_bytes) > ATTACH_BATCH_BYTES)
        {
            batches.push(std::mem::take(&mut batch));
            bytes = 0;
        }
        bytes = bytes.saturating_add(event_bytes);
        batch.push(event);
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

const MAX_ATTACH_PAGES_PER_STOP: usize = 1;
const MAX_ATTACH_PAGES_PER_SESSION_END: usize = 4;

#[allow(clippy::too_many_arguments)]
async fn sync_attached_claude_transcript(
    data_dir: &Path,
    base: &str,
    agent_wire: &str,
    routing_qs: &str,
    fp_qs: &str,
    session_id: &str,
    cwd: &str,
    home: Option<&Path>,
    runtime_env: &RuntimeEnv,
    json: &serde_json::Value,
    sanitize_config: &ai_memory_core::SanitizeConfig,
    effective_token: Option<&str>,
    complete: bool,
) {
    if fp_qs.is_empty() {
        return;
    }
    let client = build_client();
    let bearer = hook_spool::resolve_bearer(&client, data_dir, effective_token).await;
    let poll_url = format!(
        "{base}/hook/attach/poll?agent={agent_wire}{routing_qs}&session_id={}{fp_qs}",
        url_encode(session_id),
    );
    let Some(poll) =
        post_attach_poll(&client, &poll_url, bearer.as_deref(), handoff_timeout()).await
    else {
        return;
    };
    if poll.state != ai_memory_core::AttachedSessionState::Active {
        return;
    }
    let Some(run_id) = poll.run_id else {
        return;
    };
    let sanitizer = ai_memory_core::Sanitizer::new(sanitize_config)
        .unwrap_or_else(|_| ai_memory_core::Sanitizer::builtin());
    let Ok(native_identity) = ai_memory_core::NativeSessionIdentity::parse(session_id, &sanitizer)
    else {
        return;
    };
    let cwd_path = Path::new(cwd);
    let home_path = home
        .map(Path::to_path_buf)
        .or_else(home_dir)
        .unwrap_or_else(|| cwd_path.to_path_buf());
    let session_dir = claude_attach_session_dir(runtime_env, json, session_id);
    let finish_url = format!("{base}/workstream/runs/{run_id}/finish");
    let checkpoint = if complete {
        ai_memory_workstream::inspect_repository(cwd_path)
            .map(|repo| repo.checkpoint)
            .unwrap_or_default()
    } else {
        ai_memory_core::WorkstreamCheckpoint::default()
    };
    let mut window = super::transcript_capture::PageWindow::new(if complete {
        MAX_ATTACH_PAGES_PER_SESSION_END
    } else {
        MAX_ATTACH_PAGES_PER_STOP
    });
    let capture = super::transcript_capture::TranscriptCapture::for_checkout(data_dir, cwd_path);
    let mut capture_state = capture.session_state();
    let mut last_advanced_cursor = poll.source_cursor;
    let mut losses = Vec::new();
    let mut pages = 0_usize;

    while window.allows(pages) {
        pages += 1;
        let exported = match last_advanced_cursor.as_deref() {
            Some(cursor) => {
                ai_memory_workstream::export_transcript_delta_page(
                    ai_memory_workstream::ManagedHarness::Claude,
                    &home_path,
                    cwd_path,
                    session_dir.as_deref(),
                    session_id,
                    cursor,
                )
                .await
            }
            None => {
                ai_memory_workstream::export_transcript_page(
                    ai_memory_workstream::ManagedHarness::Claude,
                    &home_path,
                    cwd_path,
                    session_dir.as_deref(),
                    session_id,
                    None,
                )
                .await
            }
        };
        match exported {
            Ok(page) => {
                if page.transcript.events.iter().any(|e| {
                    ai_memory_core::NativeSessionIdentity::parse(&e.native_session_id, &sanitizer)
                        .is_err()
                }) {
                    return;
                }
                for loss in page.transcript.losses {
                    if !losses.contains(&loss) {
                        losses.push(loss);
                    }
                }
                let is_final_page = window.is_last(pages, page.has_more, &page.transcript.events);
                if complete && is_final_page && page.has_more {
                    let note = "native transcript import reached the per-hook window limit; cursor advanced and remaining events remain in the native transcript".to_string();
                    if !losses.contains(&note) {
                        losses.push(note);
                    }
                    let split = super::transcript_capture::SPLIT_TOOL_TURN_LOSS.to_string();
                    if window.split_tool_turn() && !losses.contains(&split) {
                        losses.push(split);
                    }
                }
                let events = capture
                    .filter_ledger_events_stateful(&mut capture_state, page.transcript.events);
                let page_cursor = page
                    .transcript
                    .source_cursor
                    .or_else(|| last_advanced_cursor.clone());
                if !complete && events.is_empty() && page_cursor == last_advanced_cursor {
                    return;
                }
                let batches = attach_event_batches(events);
                let final_batch_complete = complete && is_final_page;
                if batches.is_empty() {
                    let request = ai_memory_core::FinishManagedRunRequest {
                        native_session_id: Some(native_identity.as_str().to_owned()),
                        source_cursor: page_cursor.clone(),
                        events: Vec::new(),
                        complete: final_batch_complete,
                        checkpoint: if final_batch_complete {
                            checkpoint.clone()
                        } else {
                            ai_memory_core::WorkstreamCheckpoint::default()
                        },
                        losses: if final_batch_complete {
                            losses.clone()
                        } else {
                            Vec::new()
                        },
                        exit_code: final_batch_complete.then_some(0),
                    };
                    if !post_workstream_finish(
                        &client,
                        &finish_url,
                        bearer.as_deref(),
                        handoff_timeout(),
                        &request,
                    )
                    .await
                    {
                        return;
                    }
                } else {
                    let mut iter = batches.into_iter().peekable();
                    while let Some(batch) = iter.next() {
                        let is_last = iter.peek().is_none();
                        let batch_complete = final_batch_complete && is_last;
                        let request = ai_memory_core::FinishManagedRunRequest {
                            native_session_id: Some(native_identity.as_str().to_owned()),
                            source_cursor: is_last.then(|| page_cursor.clone()).flatten(),
                            events: batch,
                            complete: batch_complete,
                            checkpoint: if batch_complete {
                                checkpoint.clone()
                            } else {
                                ai_memory_core::WorkstreamCheckpoint::default()
                            },
                            losses: if batch_complete {
                                losses.clone()
                            } else {
                                Vec::new()
                            },
                            exit_code: batch_complete.then_some(0),
                        };
                        if !post_workstream_finish(
                            &client,
                            &finish_url,
                            bearer.as_deref(),
                            handoff_timeout(),
                            &request,
                        )
                        .await
                        {
                            return;
                        }
                    }
                }
                last_advanced_cursor = page_cursor;
                if is_final_page {
                    return;
                }
            }
            Err(error) if complete => {
                if last_advanced_cursor.is_some()
                    || ai_memory_workstream::native_session_exists(
                        ai_memory_workstream::ManagedHarness::Claude,
                        &home_path,
                        cwd_path,
                        session_dir.as_deref(),
                        session_id,
                    )
                    .unwrap_or(true)
                {
                    let loss = format!("native transcript import failed: {error}");
                    if !losses.contains(&loss) {
                        losses.push(loss);
                    }
                }
                let request = ai_memory_core::FinishManagedRunRequest {
                    native_session_id: Some(native_identity.into_string()),
                    source_cursor: last_advanced_cursor,
                    events: Vec::new(),
                    complete: true,
                    checkpoint,
                    losses,
                    exit_code: Some(0),
                };
                let _ = post_workstream_finish(
                    &client,
                    &finish_url,
                    bearer.as_deref(),
                    handoff_timeout(),
                    &request,
                )
                .await;
                return;
            }
            Err(_) => return,
        }
    }
}

/// Keep only the `keep` newest files in `dir` (plus `except`, always kept):
/// per-session state directories are bounded so a long-lived install does
/// not accumulate one small file per session it has ever run.
fn prune_to_newest_files(dir: &Path, except: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut stale_candidates = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            metadata.is_file().then_some((
                metadata.modified().ok(),
                entry.file_name(),
                entry.path(),
            ))
        })
        .filter(|(_, _, candidate)| candidate != except)
        .collect::<Vec<_>>();
    stale_candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let keep_others = keep.saturating_sub(1);
    for (_, _, stale) in stale_candidates.into_iter().skip(keep_others) {
        let _ = fs::remove_file(stale);
    }
}

/// Best-effort marker write with bounded retention: on failure the worst case
/// is a re-brief on the next prompt, which is acceptable.
fn mark_briefed(path: &Path) {
    let Some(parent) = path.parent() else {
        return;
    };
    if create_private_dir(parent).is_err() || fs::write(path, b"").is_err() {
        return;
    }
    prune_to_newest_files(parent, path, MAX_BRIEFED_MARKERS);
}

fn fresh_session_id(data_dir: &Path, agent: AgentKind) -> String {
    let session_id = SessionId::new().to_string();
    store_session_id(data_dir, agent, &session_id);
    session_id
}

fn payload_has_session_id(raw: &serde_json::Value) -> bool {
    [
        "session_id",
        "sessionId",
        "sessionID",
        "session",
        "conversationId",
        "taskId",
    ]
    .iter()
    .any(|key| {
        raw.get(*key)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    })
}

/// Agents whose hook payloads do not reliably carry a session id. Devin's
/// payloads may omit it; ZCode's do too (and ZCode fires `Stop` per turn with
/// no SessionEnd, so without a persisted id each turn would fragment into a
/// fresh server-side session). For these agents the hook maintains a
/// `<data_dir>/hook-state/<agent>-session-id` file so a whole agent session
/// shares one stable id. Agents whose payloads always carry an id never touch
/// this path.
fn agent_needs_session_id_state(agent_kind: AgentKind) -> bool {
    matches!(
        agent_kind,
        AgentKind::Devin | AgentKind::Zcode | AgentKind::Junie
    )
}

fn query_session_id(
    data_dir: &Path,
    agent: &str,
    event: &str,
    raw: &serde_json::Value,
    session_id_pin: Option<&str>,
) -> Option<String> {
    let agent_kind = AgentKind::from_wire(agent);
    if !agent_needs_session_id_state(agent_kind) {
        return None;
    }
    if payload_has_session_id(raw) {
        // Junie sends `session_id` on `SessionStart` and `UserPromptSubmit`,
        // while subsequent tool/stop/end events may omit it. Persist the
        // native id whenever a payload carries one so later events without one
        // stay correlated to the same session.
        if agent_kind == AgentKind::Junie
            && let (_, Some(native_id)) = canonical_context_for_agent(agent_kind, raw)
        {
            store_session_id(data_dir, agent_kind, &native_id);
        }
        return None;
    }
    if let Some(session_id) = session_id_pin {
        return Some(session_id.to_owned());
    }

    let session_id = if event == "session-start" {
        fresh_session_id(data_dir, agent_kind)
    } else {
        stored_session_id(data_dir, agent_kind)
            .unwrap_or_else(|| fresh_session_id(data_dir, agent_kind))
    };
    Some(session_id)
}

fn session_id_query_suffix(id: Option<&str>) -> String {
    id.map_or_else(String::new, |id| format!("&session_id={}", url_encode(id)))
}

/// Join the server base with a hook request path and query.
///
/// Every hook URL embeds values taken from the parsed CLI args (the agent
/// name, routing hints, a session id, repository fingerprints). CodeQL's
/// `rust/cleartext-transmission` name heuristic taints the whole `Command`
/// enum through its sensitively-named `Command::ApiKey` sibling variant, so
/// those args reach each `.post(url)` / `.get(url)` and the query keeps
/// reopening the same false positive on whichever hook sink is newest (GHSA
/// #155 on `/handoff`, alert #254 on `/hook/attach/poll`). None of the joined
/// values is a secret. Routing every hook URL through this one builder and
/// barriering its return (transmission-barriers.model.yml) stops the class
/// recurring at a single choke point, instead of dismissing each new sink.
fn hook_url(base: &str, path_and_query: &str) -> String {
    format!("{base}{path_and_query}")
}

fn resolve_hook_cwd_with(
    agent: &str,
    raw: &serde_json::Value,
    env_lookup: impl FnMut(&str) -> Option<String>,
    current_dir: impl FnOnce() -> Option<PathBuf>,
) -> Option<String> {
    let agent_kind = AgentKind::from_wire(agent);
    let (canonical_cwd, _) = canonical_context_for_agent(agent_kind, raw);
    if canonical_cwd.is_some() {
        canonical_cwd
    } else if agent_kind == AgentKind::Devin {
        resolve_cwd_with_fallbacks(raw, env_lookup, current_dir)
    } else if agent_kind == AgentKind::CodeBuddy {
        // CodeBuddy's interactive SessionStart can arrive without `cwd`; the
        // hook process then carries the documented `CODEBUDDY_PROJECT_DIR`.
        // Its process cwd is not documented, so it is never a fallback.
        let mut env_lookup = env_lookup;
        extract_cwd(raw)
            .or_else(|| env_lookup(CODEBUDDY_PROJECT_DIR_ENV))
            .filter(|s| !s.trim().is_empty())
    } else if agent_kind == AgentKind::QwenCode {
        // Qwen Code sets `QWEN_PROJECT_DIR` (and Claude/Gemini aliases) on
        // every command hook
        // (<https://qwenlm.github.io/qwen-code-docs/en/users/features/hooks/>).
        let mut env_lookup = env_lookup;
        extract_cwd(raw)
            .or_else(|| env_lookup(QWEN_PROJECT_DIR_ENV))
            .filter(|s| !s.trim().is_empty())
    } else if agent_kind == AgentKind::Qoder {
        let mut env_lookup = env_lookup;
        extract_cwd(raw)
            .or_else(|| env_lookup(QODER_PROJECT_DIR_ENV))
            .filter(|s| !s.trim().is_empty())
    } else if agent_kind == AgentKind::MinimaxCode {
        // MiniMax Code exports `MINIMAX_PROJECT_DIR` into plugin hook
        // subprocesses (`@minimax-ai/code` 0.8.3); its process cwd is never
        // used as a fallback.
        let mut env_lookup = env_lookup;
        extract_cwd(raw)
            .or_else(|| env_lookup(MINIMAX_PROJECT_DIR_ENV))
            .filter(|s| !s.trim().is_empty())
    } else {
        extract_cwd(raw).filter(|s| !s.trim().is_empty())
    }
}

/// The project directory CodeBuddy Code exports to every hook process.
const CODEBUDDY_PROJECT_DIR_ENV: &str = "CODEBUDDY_PROJECT_DIR";

/// The project directory Qwen Code exports to every command hook process.
const QWEN_PROJECT_DIR_ENV: &str = "QWEN_PROJECT_DIR";

/// The project directory Qoder exports to hook subprocesses.
const QODER_PROJECT_DIR_ENV: &str = "QODER_PROJECT_DIR";

/// The project directory MiniMax Code exports to plugin hook subprocesses.
const MINIMAX_PROJECT_DIR_ENV: &str = "MINIMAX_PROJECT_DIR";

fn cwd_query_suffix(
    agent: &str,
    raw: &serde_json::Value,
    default_strategy: Option<&str>,
) -> String {
    resolve_hook_cwd_with(agent, raw, env_lookup, || std::env::current_dir().ok())
        .map(|cwd| marker_query_suffix(&cwd, default_strategy))
        .unwrap_or_default()
}

fn after_background_drain_event_enqueue(
    data_dir: &Path,
    live_token: Option<&str>,
    spawn: impl FnOnce(&Path, Option<&str>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    spawn(data_dir, live_token)
}

/// Hidden drain-only fast path. Reads no stdin and writes no stdout.
pub async fn run_drain(data_dir: Option<PathBuf>) -> anyhow::Result<()> {
    let runtime_env = RuntimeEnv::from_process();
    let dd = resolve_data_dir_with(data_dir.as_deref(), &runtime_env);
    if !dd.is_dir() {
        // Purged (or never created): nothing was queued, and a warning has
        // nowhere useful to go since `hook-drain.log` lived in that dir.
        return Ok(());
    }
    let live_token = runtime_env.auth_token().map(str::to_owned);
    // The hook path never runs a full `Config::load` (see the fast-path
    // contract in `lib.rs`): an invalid config section elsewhere must not
    // fail the drainer. Only the spool retry policy is needed, loaded
    // tolerantly — any load error falls back to defaults.
    let config =
        Config::load_with_runtime_env(Some(&dd.join("config.toml")), Some(dd.clone()), runtime_env)
            .unwrap_or_default();
    let max_attempts = hook_spool::MaxAttempts::new(config.hook_spool.max_attempts);
    let spool = hook_spool::spool_dir(&dd);
    match hook_spool::drain_until_quiescent_with_live_token(
        &spool,
        &dd,
        background_drain_budget(),
        drain_event_timeout(),
        hook_spool::DrainLockWait::Bounded(Duration::from_secs(30)),
        live_token.as_deref(),
        max_attempts,
    )
    .await
    {
        Ok(outcome) => {
            let _ = write_drain_report(&mut std::io::stderr(), &outcome);
        }
        Err(err) => eprintln!(
            "{}",
            crate::localization::process_diagnostic(&format!(
                "ai-memory hook-drain warning: failed to acquire drain lock: {err}"
            ))
        ),
    }
    Ok(())
}

/// Report a drain pass on stderr when it ended with events undelivered.
///
/// Silent on a clean pass (nothing queued, or everything delivered) so
/// `hook-drain.log` stays warning-only, matching the rotation budget in
/// [`hook_drain_process`]. stderr, never stdout: the drainer's stdout is
/// contractually empty and the detached helper redirects stderr into the log.
///
/// Without this the drain discarded its own [`hook_spool::DrainResult`], so a
/// pass that dropped every queued event without sending it was byte-identical,
/// on both streams and in the exit code, to one that delivered them all — and
/// so was a pass that did nothing because another drainer held the lock (#493).
fn write_drain_report<W: std::io::Write>(
    w: &mut W,
    outcome: &hook_spool::LockedDrainResult,
) -> std::io::Result<()> {
    match outcome {
        // Says what this pass did, not what the spool holds: `LockBusy` is
        // returned before `drain_until_quiescent` lists anything, so the count
        // of queued events is unknown here. Asserting one would repeat, inside
        // the fix, the confusion the fix is for.
        hook_spool::LockedDrainResult::LockBusy => writeln!(
            w,
            "{}",
            crate::localization::process_diagnostic(
                "ai-memory hook-drain warning: another drainer holds the spool lock; \
             this pass attempted no delivery and left the spool untouched"
            )
        ),
        hook_spool::LockedDrainResult::Drained(result) => {
            if result.remaining == 0 && result.dropped == 0 {
                return Ok(());
            }
            // "acknowledged", not "delivered": `sent` counts what the server
            // ACKed, and an ack also covers an item the server accepted and then
            // dropped by capture policy (`accepted_indices` includes protocol
            // drops). Reporting those as delivered would assert storage the
            // drain cannot observe — the precise confusion #493 was written in.
            writeln!(
                w,
                "{}",
                crate::localization::process_diagnostic(&format!(
                    "ai-memory hook-drain warning: {} event(s) acknowledged by the server, \
                 {} still queued, {} DROPPED undelivered (past the retry cap or \
                 older than the spool TTL)",
                    result.sent, result.remaining, result.dropped
                ))
            )
        }
    }
}

fn env_lookup(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn managed_run_query_suffix_with(
    mut env_lookup: impl FnMut(&str) -> Option<String>,
    cwd: Option<&str>,
) -> String {
    env_lookup(MANAGED_RUN_ENV)
        .filter(|value| value.parse::<ManagedRunId>().is_ok())
        .map_or_else(String::new, |value| {
            let resolved = cwd
                .and_then(resolved_checkout)
                .map_or_else(String::new, |resolved| {
                    format!("&managed_cwd={}", url_encode(&resolved))
                });
            format!("&managed_run={}{resolved}", url_encode(&value))
        })
}

/// The symlink-free spelling of `cwd`, when it differs from the reported one.
///
/// `ai-memory run` records `getcwd`, which resolves symlinks, but a harness
/// that trusts `$PWD` reports the shell's logical path, and the server cannot
/// tell that the two name one directory. This goes only to the managed-run
/// boundary check: marker lookup, routing and capture exclusions compare the
/// reported path lexically and must never see a canonicalized one (#671).
/// Windows keeps the path a process was started in, so it has no such split.
#[cfg(unix)]
fn resolved_checkout(cwd: &str) -> Option<String> {
    let resolved = std::fs::canonicalize(cwd).ok()?;
    let resolved = resolved.to_str()?;
    (resolved != cwd).then(|| resolved.to_owned())
}

#[cfg(not(unix))]
fn resolved_checkout(_cwd: &str) -> Option<String> {
    None
}

/// `&session_origin=<token>` when the launcher declared a recognised origin via
/// `AI_MEMORY_SESSION_ORIGIN` (#2180). Validated against the closed set here so
/// an unknown value never reaches the wire; absent sends nothing, matching an
/// ordinary interactive session.
fn session_origin_query_suffix_with(mut env_lookup: impl FnMut(&str) -> Option<String>) -> String {
    env_lookup(SESSION_ORIGIN_ENV)
        .and_then(|value| ai_memory_core::SessionOrigin::parse_wire(&value))
        .map_or_else(String::new, |origin| {
            format!("&session_origin={}", url_encode(origin.as_str()))
        })
}

/// `&lineage=<key>` when the launcher set a valid `AI_MEMORY_LINEAGE` (#2702).
/// An invalid value is never sent: the hook writes one bounded line to
/// `diagnostics` (the value itself is not echoed) and carries on, so a typo
/// costs the lineage, never the event.
fn lineage_query_suffix_with(
    mut env_lookup: impl FnMut(&str) -> Option<String>,
    diagnostics: &mut impl std::io::Write,
) -> String {
    // Unset and blank both mean "no lineage", silently.
    let Some(raw) = env_lookup(LINEAGE_ENV).filter(|raw| !raw.trim().is_empty()) else {
        return String::new();
    };
    match ai_memory_core::SessionLineage::parse(&raw) {
        Some(lineage) => format!("&lineage={}", url_encode(lineage.as_str())),
        None => {
            let _ = writeln!(
                diagnostics,
                "ai-memory hook: ignoring {LINEAGE_ENV} ({} bytes): use 1-{} characters of \
                 A-Z a-z 0-9 . _ : -",
                raw.len(),
                ai_memory_core::SessionLineage::MAX_LEN
            );
            String::new()
        }
    }
}

/// `&auto_handoff=0` when `AI_MEMORY_AUTO_HANDOFF` turns the automatic
/// handoff off for this execution. Inherited execution context, like
/// `AI_MEMORY_RUN_ID`; anything but an explicit falsy value sends nothing, so
/// the server's `[handoff] create_on_session_end` decides.
fn auto_handoff_query_suffix_with(mut env_lookup: impl FnMut(&str) -> Option<String>) -> String {
    if env_lookup(AUTO_HANDOFF_ENV).is_some_and(|value| crate::marker::is_falsy(&value)) {
        "&auto_handoff=0".to_owned()
    } else {
        String::new()
    }
}

/// Read a positive-integer minute override from `name`, falling back to the
/// built-in short default for missing / empty / non-numeric / zero values. Clamp
/// large values so a typo cannot block a hook boundary for hours or days.
fn env_minutes(
    name: &str,
    default: Duration,
    mut lookup: impl FnMut(&str) -> Option<String>,
) -> Duration {
    parse_minutes(lookup(name), default)
}

fn parse_minutes(raw: Option<String>, default: Duration) -> Duration {
    let minutes = raw
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .map(|n| n.min(MAX_OVERRIDE_MINUTES));
    match minutes {
        Some(n) => Duration::from_secs(n * 60),
        None => default,
    }
}

/// The event token the Antigravity `PreInvocation` hook is rendered with.
/// Earlier installs render it as `session-start`; both are read the same way.
pub(crate) const ANTIGRAVITY_PRE_INVOCATION_EVENT: &str = "pre-invocation";

/// What an Antigravity `session-start` or `pre-invocation` event marks
/// (<https://antigravity.google/docs/hooks/>).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AntigravityBoundary {
    /// Any other agent or event.
    None,
    /// A later model call inside a turn, or a malformed counter: nothing to do.
    LaterInvocation,
    /// The native `SessionStart`, the only start event without `invocationNum`.
    ConversationStart,
    /// `PreInvocation` with `invocationNum` 0. The counter restarts on every
    /// user turn, so this marks a turn; it doubles as the conversation start
    /// on builds that fire no `SessionStart`.
    TurnStart,
}

fn antigravity_boundary(
    agent: AgentKind,
    event: &str,
    raw: &serde_json::Value,
) -> AntigravityBoundary {
    if agent != AgentKind::AntigravityCli {
        return AntigravityBoundary::None;
    }
    let pre_invocation = event == ANTIGRAVITY_PRE_INVOCATION_EVENT;
    if !pre_invocation && HookEvent::parse(event) != HookEvent::SessionStart {
        return AntigravityBoundary::None;
    }
    match raw.get("invocationNum") {
        None if !pre_invocation => AntigravityBoundary::ConversationStart,
        Some(counter) if counter.as_u64() == Some(0) => AntigravityBoundary::TurnStart,
        // A PreInvocation without its documented counter fails closed so a
        // later invocation can never consume a handoff.
        _ => AntigravityBoundary::LaterInvocation,
    }
}

fn should_process_hook_event(agent: AgentKind, event: &str, raw: &serde_json::Value) -> bool {
    antigravity_boundary(agent, event, raw) != AntigravityBoundary::LaterInvocation
}

/// The SessionStart `source` of an Antigravity conversation that an in-app
/// `/clear` opened: `clear:<replaced conversation id>`. Its hook payload does
/// not say how a conversation started, and a nested `agy -p` looks the same,
/// so the server checks the replaced id against the run before moving it.
fn antigravity_clear_source(home: Option<&Path>, raw: &serde_json::Value) -> Option<String> {
    let conversation = raw.get("conversationId")?.as_str()?;
    let workspace = raw
        .get("workspacePaths")?
        .as_array()?
        .iter()
        .filter_map(serde_json::Value::as_str)
        .find(|path| !path.trim().is_empty())?;
    ai_memory_workstream::antigravity_cleared_from(home?, Path::new(workspace), None, conversation)
        .ok()
        .flatten()
        .map(|(replaced, _)| format!("clear:{replaced}"))
}

/// `<data_dir>/briefed/agy-start-<conversationId>`, which records that an
/// Antigravity conversation already started; `None` without a conversation id.
/// A managed run that resumes the conversation starts it again, or it would
/// never receive what the other harnesses did in between.
fn antigravity_conversation_start_marker(
    data_dir: &Path,
    raw: &serde_json::Value,
    managed_run: Option<&str>,
) -> Option<PathBuf> {
    let conversation = raw
        .get("conversationId")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    let mut name = format!("agy-start-{}", sanitize_briefed_key(conversation));
    if let Some(run) = managed_run.map(str::trim).filter(|run| !run.is_empty()) {
        name.push('@');
        name.push_str(&sanitize_briefed_key(run));
    }
    Some(data_dir.join("briefed").join(name))
}

/// Claims an Antigravity conversation's start atomically. `create_new` lets
/// exactly one of a concurrent native SessionStart and first-turn
/// PreInvocation win, so only one of them posts session-start and claims a
/// handoff. `false` means the conversation already started; any other
/// failure counts as a win, as the best-effort marker always has (the worst
/// case is a repeated start, never a lost one).
fn claim_conversation_start(marker: &Path) -> bool {
    if let Some(parent) = marker.parent() {
        let _ = create_private_dir(parent);
    }
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(marker)
    {
        Ok(_) => {
            // Rewrites the empty marker and applies the bounded retention.
            mark_briefed(marker);
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(_) => true,
    }
}

/// Transcript read cursors kept at once. A cursor that falls out only makes
/// the next read of its conversation start over, and the server's ingest
/// keys drop the prompts it already has.
const MAX_ANTIGRAVITY_TRANSCRIPT_CURSORS: usize = 256;
/// Cursor files are tiny JSON objects. Refuse a corrupted or replaced file
/// before it can make a lifecycle hook allocate without a useful bound.
const MAX_ANTIGRAVITY_TRANSCRIPT_CURSOR_BYTES: u64 = 16 * 1024;
/// Filesystem work for transcript recovery must not hold up the harness. A
/// timeout leaves the cursor untouched, so the next hook retries the read.
#[cfg(not(test))]
const ANTIGRAVITY_TRANSCRIPT_READ_BUDGET: Duration = Duration::from_millis(100);
// A late transcript worker defers prompts to the next hook. Give ordering
// tests room for CI scheduling. The deadline test passes its own short budget.
#[cfg(test)]
const ANTIGRAVITY_TRANSCRIPT_READ_BUDGET: Duration = Duration::from_secs(5);

/// `<data_dir>/hook-state/antigravity-transcripts/<conversationId>.json`.
fn antigravity_transcript_cursor_path(data_dir: &Path, conversation: &str) -> PathBuf {
    data_dir
        .join("hook-state")
        .join("antigravity-transcripts")
        .join(format!("{}.json", sanitize_briefed_key(conversation)))
}

fn load_antigravity_transcript_cursor(path: &Path) -> ai_memory_hooks::TranscriptCursor {
    let Some(bytes) = fs::File::open(path).ok().and_then(|file| {
        let mut bytes = Vec::new();
        file.take(MAX_ANTIGRAVITY_TRANSCRIPT_CURSOR_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        (bytes.len() as u64 <= MAX_ANTIGRAVITY_TRANSCRIPT_CURSOR_BYTES).then_some(bytes)
    }) else {
        return ai_memory_hooks::TranscriptCursor::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Atomic (private random temp + fsync + rename + parent fsync) and best
/// effort, with bounded retention: a lost write only makes the next read
/// repeat prompts the server drops by key.
fn store_antigravity_transcript_cursor(path: &Path, cursor: &ai_memory_hooks::TranscriptCursor) {
    let (Some(dir), Ok(bytes)) = (path.parent(), serde_json::to_vec(cursor)) else {
        return;
    };
    if ai_memory_wiki::write_atomic(path, &bytes).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut others = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.path() != path
                && entry.path().extension().and_then(|ext| ext.to_str()) == Some("json")
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect::<Vec<_>>();
    others.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, stale) in others
        .into_iter()
        .skip(MAX_ANTIGRAVITY_TRANSCRIPT_CURSORS.saturating_sub(1))
    {
        let _ = fs::remove_file(stale);
    }
}

/// Whether the live hooks already captured prompts of this conversation
/// from its transcript, so `finalize-session` must not replay them again
/// from `history.jsonl`.
pub(crate) fn antigravity_transcript_prompts_captured(data_dir: &Path, conversation: &str) -> bool {
    load_antigravity_transcript_cursor(&antigravity_transcript_cursor_path(data_dir, conversation))
        .prompts
        > 0
}

/// Ingest key of a recovered prompt: stable per conversation, step, time and
/// text, so a repeated read (a lost cursor, a crash before it was stored, a
/// rewind that re-reads the file) is dropped by the server instead of stored
/// twice, while a new prompt that reuses a rewound step number is not.
fn antigravity_prompt_ingest_key(
    conversation: &str,
    prompt: &ai_memory_hooks::TranscriptPrompt,
) -> String {
    let step = prompt.step_index.map_or_else(
        || format!("offset:{}", prompt.line_offset),
        |step| format!("step:{step}"),
    );
    let text = lower_hex(Sha256::digest(prompt.text.as_bytes()));
    let created_at = prompt.created_at.as_deref().unwrap_or("");
    let mut hasher = Sha256::new();
    for part in [
        "antigravity-transcript-prompt",
        conversation,
        step.as_str(),
        created_at,
        text.as_str(),
    ] {
        hasher.update(part.len().to_be_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = lower_hex(hasher.finalize());
    format!("agy_{}", &digest[..60])
}

/// Stable identity for a native tool callback, before capture policy can
/// replace its envelope. The receiver scopes the key by project and checks
/// the canonical session's owner and agent before applying deduplication.
fn native_tool_ingest_key(
    agent: AgentKind,
    event: HookEvent,
    raw: &serde_json::Value,
) -> Option<String> {
    let source_event = raw.get("hook_event_name")?.as_str()?;
    match (agent, event, source_event) {
        (AgentKind::Codex | AgentKind::ClaudeCode, HookEvent::PreToolUse, "PreToolUse")
        | (AgentKind::Codex | AgentKind::ClaudeCode, HookEvent::PostToolUse, "PostToolUse")
        | (AgentKind::ClaudeCode, HookEvent::PostToolUse, "PostToolUseFailure") => {}
        _ => return None,
    }
    let identity = |key| {
        raw.get(key)?
            .as_str()
            .filter(|id| ai_memory_hooks::capture_policy::valid_call_id(id))
    };
    let call_id = identity("tool_use_id")?;
    let session = raw.get("session_id")?.as_str()?;
    if session.trim().is_empty() {
        return None;
    }
    let session = SessionId::from_native(session);
    let turn_id = if agent == AgentKind::Codex {
        identity("turn_id")?
    } else {
        ""
    };
    let agent_id = match raw.get("agent_id") {
        None | Some(serde_json::Value::Null) => "",
        Some(_) => identity("agent_id")?,
    };

    let mut hasher = Sha256::new();
    for part in [
        b"native-tool-callback-v1".as_slice(),
        agent.as_str().as_bytes(),
        session.as_bytes(),
        source_event.as_bytes(),
        turn_id.as_bytes(),
        agent_id.as_bytes(),
        call_id.as_bytes(),
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    Some(lower_hex(hasher.finalize()))
}

/// Recovered Antigravity prompts (and optional turn-final reply) ready to
/// spool, plus the cursor to store once they are.
struct AntigravityPromptEvents {
    /// `(ingest key, body)` of each `user-prompt` event, in transcript order.
    events: Vec<(String, String)>,
    /// Turn-final `PLANNER_RESPONSE` reply when `include_reply` was true.
    reply: Option<ai_memory_hooks::TranscriptReply>,
    /// Session totals from a complete transcript when the status line was absent.
    usage: Option<serde_json::Value>,
    /// Previous `last_reply_step` before this read, so `last_reply_step` is
    /// persisted only once the `Stop` entry itself is spooled.
    prior_last_reply_step: Option<u64>,
    /// Previous `reply_offset` before this read, restored if spooling `Stop` fails.
    prior_reply_offset: Option<u64>,
    cursor_path: PathBuf,
    cursor: ai_memory_hooks::TranscriptCursor,
}

struct PendingStopCursor {
    cursor_path: PathBuf,
    full_cursor: ai_memory_hooks::TranscriptCursor,
    reply_step: Option<u64>,
    prior_reply_step: Option<u64>,
    prior_reply_offset: Option<u64>,
    reply_line_offset: u64,
}

fn run_before_deadline<T: Send + 'static>(
    budget: Duration,
    task: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("ai-memory-antigravity-transcript".into())
        .spawn(move || {
            let _ = sender.send(task());
        })
        .ok()?;
    receiver.recv_timeout(budget).ok()
}

/// Additional operator-owned Antigravity transcript roots, OS path-list
/// separated (`:` on Unix, `;` on Windows). Never read from `.ai-memory.toml`
/// or hook payloads.
const ANTIGRAVITY_TRANSCRIPT_ROOTS_ENV: &str = "AI_MEMORY_ANTIGRAVITY_TRANSCRIPT_ROOTS";

fn parse_antigravity_transcript_roots_from_toml(raw: &str) -> Vec<PathBuf> {
    let Ok(doc) = raw.parse::<toml_edit::DocumentMut>() else {
        return Vec::new();
    };
    let Some(array) = doc
        .get("capture")
        .and_then(toml_edit::Item::as_table_like)
        .and_then(|table| table.get("antigravity_transcript_roots"))
        .and_then(toml_edit::Item::as_array)
    else {
        return Vec::new();
    };
    array
        .iter()
        .filter_map(toml_edit::Value::as_str)
        .filter(|entry| !entry.trim().is_empty())
        .map(PathBuf::from)
        .collect()
}

fn antigravity_extra_transcript_roots(data_dir: &Path, runtime_env: &RuntimeEnv) -> Vec<PathBuf> {
    antigravity_extra_transcript_roots_with(data_dir, |name| runtime_env.var_os(name))
}

fn antigravity_extra_transcript_roots_with(
    data_dir: &Path,
    mut lookup: impl FnMut(&str) -> Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let config_path = data_dir.join("config.toml");
    if let Ok(raw) = fs::read_to_string(&config_path) {
        roots.extend(parse_antigravity_transcript_roots_from_toml(&raw));
    }
    if let Some(raw) = lookup(ANTIGRAVITY_TRANSCRIPT_ROOTS_ENV) {
        for path in std::env::split_paths(&raw) {
            if !path.as_os_str().is_empty() && !roots.contains(&path) {
                roots.push(path);
            }
        }
    }
    roots
}

/// The `user-prompt` events for the prompts Antigravity wrote to this
/// conversation's transcript since the last read. Even when newer Antigravity
/// hook payloads include `lastUserInput`, live capture deliberately reads
/// prompts exclusively from `transcriptPath` (`USER_INPUT` steps keyed by
/// `step_index`, preserving `operator_authored` `[profile]` provenance and
/// per-step deduplication; #2164, #2523), validated inside the conversation's
/// own `brain/<conversationId>/` directory under `home` or an
/// operator-configured extra root
/// ([`ai_memory_hooks::antigravity_transcript_path_with_roots`]).
/// Each body keeps the event's conversation and workspace fields so the
/// server scopes it like the event itself, and is capped and scrubbed like
/// any client-side prompt; the server sanitizes it again on ingest.
fn antigravity_transcript_prompt_events(
    data_dir: &Path,
    home: Option<&Path>,
    raw: &serde_json::Value,
    extra_roots: Vec<PathBuf>,
    include_reply: bool,
    include_usage: bool,
) -> Option<AntigravityPromptEvents> {
    let conversation = ai_memory_hooks::antigravity_conversation_id(raw)?.to_owned();
    let declared = raw.get("transcriptPath")?.as_str()?.to_owned();
    let request = serde_json::json!({
        "conversationId": conversation.clone(),
        "transcriptPath": declared,
    });
    let home = home?.to_owned();
    let cursor_path = antigravity_transcript_cursor_path(data_dir, &conversation);
    let started = std::time::Instant::now();
    let (cursor_path, prior_last_reply_step, prior_reply_offset, read, transcript) =
        run_before_deadline(ANTIGRAVITY_TRANSCRIPT_READ_BUDGET, move || {
            let transcript = ai_memory_hooks::antigravity_transcript_path_with_roots(
                &request,
                &home,
                &extra_roots,
            )?;
            let cursor = load_antigravity_transcript_cursor(&cursor_path);
            let prior_last_reply_step = cursor.last_reply_step;
            let prior_reply_offset = cursor.reply_offset;
            let read = ai_memory_hooks::read_transcript_turn(&transcript, &cursor, include_reply)?;
            Some((
                cursor_path,
                prior_last_reply_step,
                prior_reply_offset,
                read,
                transcript,
            ))
        })??;
    // Preserve prompt and reply delivery even if the optional usage scan
    // exhausts the remainder of this hook's existing transcript deadline.
    let remaining_scan_bytes = read.remaining_scan_bytes;
    let usage = (include_usage && remaining_scan_bytes > 0)
        .then(|| {
            let remaining = ANTIGRAVITY_TRANSCRIPT_READ_BUDGET.checked_sub(started.elapsed())?;
            run_before_deadline(remaining, move || {
                ai_memory_hooks::antigravity::read_transcript_usage(
                    &transcript,
                    remaining_scan_bytes,
                )
            })?
        })
        .flatten();
    let mut events = Vec::with_capacity(read.prompts.len());
    for prompt in &read.prompts {
        let mut body = serde_json::Map::new();
        for key in ["conversationId", "workspacePaths", "cwd", "modelName"] {
            if let Some(value) = raw.get(key) {
                body.insert(key.into(), value.clone());
            }
        }
        body.insert("prompt".into(), prompt.text.clone().into());
        if let Some(at) = &prompt.created_at {
            body.insert("occurred_at".into(), at.clone().into());
        }
        let mut body = serde_json::Value::Object(body);
        ai_memory_hooks::cap_lifecycle_body_for_client(&mut body, HookEvent::UserPrompt);
        events.push((
            antigravity_prompt_ingest_key(&conversation, prompt),
            serde_json::to_string(&body).ok()?,
        ));
    }
    Some(AntigravityPromptEvents {
        events,
        reply: read.reply,
        usage,
        prior_last_reply_step,
        prior_reply_offset,
        cursor_path,
        cursor: read.cursor,
    })
}

/// A `--agent claude-code` hook invoked by Cursor (it runs Claude Code's
/// settings too) is a duplicate when Cursor's own ai-memory hooks are also
/// installed: the native `--agent cursor` hook already delivers the same
/// event. Dropping it keeps one observation per Cursor event (#721). The
/// installed check runs last so ordinary Claude Code events never touch disk.
fn is_redundant_cursor_copy(
    agent: AgentKind,
    raw: &serde_json::Value,
    cursor_hooks_installed: impl FnOnce() -> bool,
) -> bool {
    agent == AgentKind::ClaudeCode
        && ai_memory_hooks::agent_from_payload(raw) == Some(AgentKind::Cursor)
        && cursor_hooks_installed()
}

/// A plugin-launched event that a settings-file hook already delivers, or
/// that belongs to a session with no project folder (#1166). Ordinary
/// settings-file hooks carry no origin and never take this path.
fn is_dropped_plugin_copy(
    args: &HookArgs,
    raw: &serde_json::Value,
    mut lookup: impl FnMut(&str) -> Option<String>,
) -> bool {
    use super::plugin_origin::{PluginOrigin, drops_plugin_event, settings_files_for};
    let Some(origin) = PluginOrigin::from_env(&mut lookup) else {
        return false;
    };
    let (cwd, _) = hook_context(&args.agent, raw);
    let settings = settings_files_for(origin, cwd.as_deref(), &mut lookup);
    let harness_event = raw
        .get("hook_event_name")
        .and_then(serde_json::Value::as_str);
    drops_plugin_event(
        origin,
        &args.event,
        harness_event,
        cwd.as_deref(),
        &settings,
    )
}

fn write_success_response<W: std::io::Write>(
    stdout: &mut W,
    agent: AgentKind,
    event: HookEvent,
) -> std::io::Result<()> {
    if matches!(agent, AgentKind::KiroCli | AgentKind::Junie) {
        // Kiro adds successful SessionStart/UserPromptSubmit stdout to model
        // context, and v2/v3 Stop parse stdout for a block decision. Junie
        // treats empty stdout as valid on every hook event and injects
        // non-empty UserPromptSubmit/PreToolUse/PostToolUse/Stop stdout as
        // context. Capture-only hooks therefore stay silent unless real
        // context is emitted.
        Ok(())
    } else if matches!(
        agent,
        AgentKind::Muse
            | AgentKind::CodeBuddy
            | AgentKind::WorkBuddy
            | AgentKind::IbmBob
            | AgentKind::QwenCode
            | AgentKind::Qoder
            | AgentKind::MinimaxCode
    ) && matches!(event, HookEvent::SessionStart | HookEvent::UserPrompt)
    {
        // Muse and IBM Bob add SessionStart and UserPromptSubmit stdout to the
        // turn as context, CodeBuddy and WorkBuddy append exit-0 stdout of both
        // to the session, and Qwen Code injects both as tagged model context,
        // and MiniMax Code reads both as additional context, so a
        // capture-only reply stays empty rather than put `{}` in front of the
        // model on every prompt.
        Ok(())
    } else if event == HookEvent::UserPrompt && agent.user_prompt_injects_handoff() {
        // Kimi Code injects any non-empty UserPromptSubmit stdout into the turn
        // verbatim, so a `{}` here would become user-visible text on every
        // prompt a gate dropped (allowlist, capture policy, refused profile).
        Ok(())
    } else if agent == AgentKind::AntigravityCli && event == HookEvent::PreToolUse {
        writeln!(stdout, r#"{{"decision": "allow"}}"#)
    } else if agent == AgentKind::AntigravityCli && event == HookEvent::Stop {
        writeln!(stdout, r#"{{"decision":""}}"#)
    } else {
        writeln!(stdout, "{{}}")
    }
}

const GROK_ADDITIONAL_CONTEXT_CHARS: usize = 10_000;

/// Grok carries the handoff and the recap in one `additionalContext`, clipped
/// at [`GROK_ADDITIONAL_CONTEXT_CHARS`]. The recap is asked to fit the room
/// the handoff leaves, so the clip never cuts its closing fence. `None` when
/// that room is under the smallest recap the server renders: the recap then
/// waits for the next tool result, which has the whole field to itself.
fn grok_recap_room(handoff_chars: usize) -> Option<usize> {
    const JOIN: usize = "\n\n".len();
    GROK_ADDITIONAL_CONTEXT_CHARS
        .checked_sub(handoff_chars + JOIN)
        .filter(|room| *room >= ai_memory_hooks::RECAP_BUDGET_MIN)
}

fn grok_post_tool_handoff_envelope(handoff: &str) -> serde_json::Value {
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PostToolUse",
            "additionalContext": clip_chars(handoff, GROK_ADDITIONAL_CONTEXT_CHARS),
        }
    })
}

fn payload_is_subagent(raw: &serde_json::Value) -> bool {
    [
        "subagentType",
        "subagent_type",
        "agent_type",
        "agent_id",
        "parentSessionId",
    ]
    .iter()
    .any(|key| {
        raw.get(*key)
            .and_then(|value| value.as_str())
            .is_some_and(|text| !text.trim().is_empty())
    })
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(12);
    let mut out: String = text.chars().take(keep).collect();
    out.push_str("\n[truncated]");
    out
}

fn handoff_shown_path(
    data_dir: &Path,
    agent: &str,
    session_id: Option<&str>,
    cwd: Option<&str>,
) -> PathBuf {
    let key = briefed_marker_path(data_dir, agent, session_id, cwd);
    data_dir
        .join("handoff-shown")
        .join(key.file_name().unwrap_or_default())
}

/// A Grok "reload context" request waits for the session's next tool result.
/// Grok reuses a session id after `SessionEnd`, so an unanswered request
/// must not outlive the moment it was made.
const RECAP_MARKER_TTL: Duration = Duration::from_secs(30 * 60);
/// Codex previews model-visible hook output past about 2,500 tokens, so it
/// asks for a recap that stays under that even at three chars per token.
const CODEX_RECAP_BUDGET: usize = 6_000;

fn recap_pending_path(
    data_dir: &Path,
    agent: &str,
    session_id: Option<&str>,
    cwd: Option<&str>,
) -> PathBuf {
    let key = briefed_marker_path(data_dir, agent, session_id, cwd);
    data_dir
        .join("recap-pending")
        .join(key.file_name().unwrap_or_default())
}

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Record a reload request for delivery on a later event. Best effort: a
/// failed write only means the request is not delivered.
fn mark_recap_pending(path: &Path) {
    if let Some(parent) = path.parent()
        && create_private_dir(parent).is_ok()
    {
        let _ = fs::write(path, unix_now_secs().to_string());
    }
}

/// Whether a recorded reload request is still due. A stale or unreadable
/// marker is removed.
fn recap_pending_is_fresh(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let fresh = text
        .trim()
        .parse::<u64>()
        .is_ok_and(|at| unix_now_secs().saturating_sub(at) <= RECAP_MARKER_TTL.as_secs());
    if !fresh {
        let _ = fs::remove_file(path);
    }
    fresh
}

fn recap_url(base: &str, agent: &str, session_id: &str, budget: Option<usize>) -> String {
    let budget_qs = budget.map_or_else(String::new, |n| format!("&budget={n}"));
    format!(
        "{base}/recap?agent={agent}&session_id={}{budget_qs}",
        url_encode(session_id)
    )
}

/// The post-compaction anchor's size. A compaction already left the context
/// tight, so it asks for the server's default rather than a recap's room. One
/// budget serves every agent because it already fits Codex's limit.
const ANCHOR_BUDGET: usize = 2_000;
const _: () = assert!(ANCHOR_BUDGET <= CODEX_RECAP_BUDGET);
/// The first line of a real anchor. A server that predates `mode=anchor`
/// ignores it and answers with the full recap (up to 8,000 chars), and an
/// unknown or refused session gets a "no session is recorded" notice; neither
/// starts with this, so neither is injected automatically. A session with no
/// prompts yet still gets its short anchor, which names where the record is.
pub(crate) const ANCHOR_HEADER: &str = ai_memory_core::compaction_recap::ANCHOR_HEADER_PREFIX;

/// Whether a `SessionStart` is the one an agent fires right after a context
/// compaction (`source: "compact"`). Any agent that says so is mid-session,
/// so none of them claims the startup packet; only
/// [`injects_compaction_anchor`] agents get the anchor in its place.
fn is_compaction_session_start(raw: &serde_json::Value) -> bool {
    raw.get("source").and_then(serde_json::Value::as_str) == Some("compact")
}

/// Whether a compaction `SessionStart` should carry the session anchor: the
/// agents documented to add its `additionalContext` to the compacted context:
/// - Claude Code: <https://code.claude.com/docs/en/hooks> ("Re-inject
///   context after compaction", `source: "compact"`);
/// - Codex: <https://learn.chatgpt.com/docs/hooks> (`source: "compact"`,
///   queued after a compaction and run before the next model request);
/// - Factory Droid: <https://docs.factory.com/reference/hooks-reference>
///   (`source: "compact"`, appended to the new session context).
///
/// Muse reports a `compact` source but publishes no output contract for it,
/// and Cursor runs Claude Code's settings with unverified handling of the
/// envelope, so neither gets an anchor.
///
/// A subagent's compaction gets none either: the anchor quotes the session's
/// own prompts as the source of truth for the task, and in a subagent that is
/// the parent's task, not the one it was given.
fn injects_compaction_anchor(agent: AgentKind, raw: &serde_json::Value) -> bool {
    matches!(
        agent,
        AgentKind::ClaudeCode | AgentKind::Codex | AgentKind::Droid
    ) && is_compaction_session_start(raw)
        && ai_memory_hooks::agent_from_payload(raw) != Some(AgentKind::Cursor)
        && !fired_in_a_subagent(raw)
}

/// Whether a hook fired inside a subagent (or an in-process teammate) rather
/// than in the session's own agent, which share one `session_id`. Claude Code
/// names it with `agent_id` (<https://code.claude.com/docs/en/hooks>, common
/// input fields) and sends it on a subagent's `PreCompact` and post-compaction
/// `SessionStart` since v2.1.323 (changelog: "Fixed `PreCompact`, `PostCompact`
/// and post-compaction `SessionStart` hooks not receiving `agent_id` and
/// `agent_type` when a subagent compacts"). `agent_type` alone marks nothing:
/// it is also set on a main session started with `--agent`.
fn fired_in_a_subagent(raw: &serde_json::Value) -> bool {
    raw.get("agent_id")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|id| !id.trim().is_empty())
}

/// `GET /recap?mode=anchor`: the session's first and latest operator prompts,
/// re-grounding the agent after the summary dropped them.
fn anchor_url(base: &str, agent: &str, session_id: &str) -> String {
    format!(
        "{}&mode=anchor",
        recap_url(base, agent, session_id, Some(ANCHOR_BUDGET))
    )
}

/// A `UserPromptSubmit` hook's `hookSpecificOutput.additionalContext`:
/// Claude Code places it alongside the submitted prompt (used for both the
/// compaction recap and the mid-session inbox notice, #1942).
fn user_prompt_context_envelope(context: &str) -> serde_json::Value {
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "UserPromptSubmit",
            "additionalContext": context,
        }
    })
}

fn session_start_handoff_envelope(agent: AgentKind, handoff: String) -> serde_json::Value {
    if agent == AgentKind::AntigravityCli {
        // A system message stays in the conversation for later turns; an
        // `ephemeralMessage` would be dropped after the first one.
        serde_json::json!({
            "injectSteps": [{
                "systemMessage": { "systemMessage": handoff },
            }]
        })
    } else if agent == AgentKind::CopilotCli {
        // Copilot CLI requires the SessionStart output envelope itself, rather
        // than Claude Code's nested hookSpecificOutput shape.
        serde_json::json!({
            "additionalContext": handoff,
        })
    } else {
        serde_json::json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": handoff,
            }
        })
    }
}

/// The `claude-code` agent adds a `SubagentStart` hook's `additionalContext`
/// to the subagent's context before its first prompt.
fn subagent_start_brief_envelope(brief: &str) -> serde_json::Value {
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "SubagentStart",
            "additionalContext": brief,
        }
    })
}

/// Hermes adds a hook's stdout to the turn only as a JSON object whose
/// `context` is a non-blank string (`_parse_context` in
/// `agent/shell_hooks.py`); plain text and every other key are dropped.
fn hermes_prompt_context_envelope(handoff: String) -> serde_json::Value {
    serde_json::json!({ "context": handoff })
}

/// The variable Hermes exports `terminal.cwd` through, to its tools and to
/// every hook process (`hermes_cli/cli_config_load.py`, `gateway/run.py`).
const HERMES_TERMINAL_CWD_ENV: &str = "TERMINAL_CWD";

/// Set to "1" in a Hermes gateway process (`gateway/run.py`); hooks inherit it.
const HERMES_GATEWAY_ENV: &str = "_HERMES_GATEWAY";

/// The profile a multiplexing Hermes gateway runs as (`profiles_to_serve`).
pub(crate) const HERMES_GATEWAY_HOST_PROFILE: &str = "default";

/// The Hermes session's working directory, when the hook process carries one
/// that exists here. A container backend can export a path that exists only
/// inside the sandbox, and a relative value names nothing, so either falls
/// back to the payload cwd.
///
/// A multiplexing gateway serves every profile from the default profile's
/// process. Its environment holds the default profile's `terminal.cwd`, while
/// each other profile's lives in a per-turn scope its hooks never see, so in
/// a gateway the variable is trusted only for an event the default profile
/// fired. A standalone gateway of another profile loses it too: nothing in
/// the hook's environment tells it apart from a multiplexed one.
fn hermes_terminal_cwd(runtime_env: &RuntimeEnv, profile: Option<&str>) -> Option<String> {
    if hermes_in_gateway(runtime_env) && profile != Some(HERMES_GATEWAY_HOST_PROFILE) {
        return None;
    }
    let path = PathBuf::from(runtime_env.var_os(HERMES_TERMINAL_CWD_ENV)?);
    if !path.is_absolute() || !path.is_dir() {
        return None;
    }
    path.to_str().map(str::to_owned)
}

fn hermes_in_gateway(runtime_env: &RuntimeEnv) -> bool {
    runtime_env
        .var_os(HERMES_GATEWAY_ENV)
        .is_some_and(|value| value == "1")
}

/// A gateway event of a profile other than the host's, routed by an
/// `.ai-memory.toml` the operator placed in that profile's own Hermes home.
/// Its `terminal.cwd` never reaches the hook (see `hermes_terminal_cwd`), so
/// without this every bot profile of a gateway lands in the gateway's own
/// cwd. The profile directory is used only when it holds its own marker: an
/// unmarked profile keeps the process cwd it always had, rather than turning
/// into a project named after the profile.
///
/// The name comes from the payload, so it must be a Hermes profile id
/// (`PROFILE_ID_RE` in `hermes_constants.py`) before it becomes a path
/// component. Profiles live in `<root>/profiles/<name>` (`get_profile_dir` in
/// `hermes_cli/profiles.py`), where the root is the gateway's `HERMES_HOME`,
/// else the platform default (`%LOCALAPPDATA%\hermes` on Windows, `~/.hermes`
/// elsewhere); a standalone gateway of a named profile runs with that
/// profile's directory as its `HERMES_HOME`.
fn hermes_profile_marker_cwd(runtime_env: &RuntimeEnv, profile: Option<&str>) -> Option<String> {
    if !hermes_in_gateway(runtime_env) || runtime_env.ignore_marker() {
        return None;
    }
    let profile = profile.filter(|name| {
        *name != HERMES_GATEWAY_HOST_PROFILE
            && crate::commands::path_util::is_hermes_profile_id(name)
    })?;
    let hermes_home = crate::commands::path_util::hermes_home(
        runtime_env,
        runtime_env.home_dir().map(Path::new),
    )?;
    let dir = super::hermes_session::named_profile_dir(hermes_home, profile);
    if !dir.is_absolute() || !dir.join(".ai-memory.toml").is_file() {
        return None;
    }
    dir.to_str().map(str::to_owned)
}

/// The directory a Hermes gateway session was opened in, as Hermes recorded
/// it. Inside a gateway neither the payload nor the environment names it (see
/// `hermes_session`); outside one the hook's own environment is the session's.
/// Read from the shaped body, so a gateway `/new` asks about the session that
/// is ending.
fn hermes_recorded_cwd(
    runtime_env: &RuntimeEnv,
    profile: Option<&str>,
    json: &serde_json::Value,
) -> Option<String> {
    if !hermes_in_gateway(runtime_env) {
        return None;
    }
    let session_id = json.get("session_id").and_then(serde_json::Value::as_str)?;
    super::hermes_session::recorded_cwd(runtime_env, profile, session_id)
}

/// Run a single hook end-to-end. Always returns Ok and always writes a JSON
/// object to stdout — a hook must never fail the agent.
///
/// `data_dir` is the resolved global `--data-dir` (if any); used to locate the
/// spool and the stored OIDC token.
pub async fn run(data_dir: Option<PathBuf>, args: HookArgs) -> anyhow::Result<()> {
    if AgentKind::from_wire(&args.agent) == AgentKind::AntigravityCli && args.event == "statusline"
    {
        let stdin_bytes = read_capped_stdin(std::io::stdin(), MAX_HOOK_STDIN_BYTES);
        let runtime_env = RuntimeEnv::from_process();
        let dd = resolve_data_dir_with(data_dir.as_deref(), &runtime_env);
        let code = run_antigravity_statusline(
            &dd,
            args.chain_command_b64.as_deref(),
            &stdin_bytes,
            &mut std::io::stdout(),
            &mut std::io::stderr(),
        );
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }
    let payload = read_capped_stdin_string(std::io::stdin(), MAX_HOOK_STDIN_BYTES);
    let mut stdout = std::io::stdout();
    run_with_payload(
        data_dir,
        args,
        payload,
        &mut stdout,
        spawn_background_drainer,
    )
    .await
}

/// Bound on hook stdin, so a runaway payload cannot exhaust memory.
///
/// Deliberately far above the spool entry cap: an event is parsed and then
/// compacted before it is spooled, so a tool result carrying a base64 image or
/// PDF of tens of MiB still leaves a spool entry of a few hundred bytes, and
/// the turn-ending `Stop` and the prompt are capped the same way. The largest
/// request the Anthropic Messages API accepts is 128 MB
/// (<https://platform.claude.com/docs/en/api/overview#request-size-limits>),
/// so any one result a model can be shown fits. A longer payload is cut here,
/// no longer parses as JSON, and is skipped with the usual warning: its missing
/// tail could hold the subagent marker or the paths `ignore_paths` judges, so
/// capturing the readable part would not be safe.
const MAX_HOOK_STDIN_BYTES: u64 = 128 * 1024 * 1024;

/// Read at most `max` bytes of hook stdin. Anything past that is read and
/// discarded, so the harness writing it does not take an EPIPE.
fn read_capped_stdin<R: std::io::Read>(mut reader: R, max: u64) -> Vec<u8> {
    let mut buf = Vec::new();
    if reader.by_ref().take(max).read_to_end(&mut buf).is_ok() {
        let _ = std::io::copy(&mut reader, &mut std::io::sink());
    }
    buf
}

/// [`read_capped_stdin`] as text; invalid UTF-8 yields an empty payload.
fn read_capped_stdin_string<R: std::io::Read>(reader: R, max: u64) -> String {
    String::from_utf8(read_capped_stdin(reader, max)).unwrap_or_default()
}

/// Observe an Antigravity CLI `statusLine` payload on stdin, update the
/// bounded per-session usage snapshot under `<data_dir>/antigravity-usage/`,
/// and optionally chain a pre-existing user `statusLine` command with the exact
/// stdin bytes, forwarding its stdout, stderr and exit code untouched.
fn run_antigravity_statusline<O, E>(
    data_dir: &Path,
    chain_command_b64: Option<&str>,
    stdin_bytes: &[u8],
    stdout: &mut O,
    stderr: &mut E,
) -> i32
where
    O: std::io::Write,
    E: std::io::Write,
{
    let json_slice = stdin_bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(stdin_bytes);
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(json_slice) {
        let _ = super::session_usage::record_antigravity_statusline_usage(data_dir, &value);
    }
    let Some(encoded) = chain_command_b64.filter(|s| !s.trim().is_empty()) else {
        return 0;
    };
    use base64::Engine as _;
    let Ok(decoded_bytes) = base64::engine::general_purpose::STANDARD.decode(encoded.trim()) else {
        return 0;
    };
    let Ok(command) = String::from_utf8(decoded_bytes) else {
        return 0;
    };
    let command = command.trim();
    if command.is_empty() {
        return 0;
    }
    #[cfg(windows)]
    let mut child_cmd = {
        let mut cmd = std::process::Command::new("cmd");
        cmd.arg("/C").arg(command);
        cmd
    };
    #[cfg(not(windows))]
    let mut child_cmd = {
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    };
    let Ok(mut child) = child_cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
    else {
        return 127;
    };
    if let Some(mut child_stdin) = child.stdin.take() {
        use std::io::Write as _;
        let _ = child_stdin.write_all(stdin_bytes);
    }
    let Ok(output) = child.wait_with_output() else {
        return 1;
    };
    let _ = stdout.write_all(&output.stdout);
    let _ = stderr.write_all(&output.stderr);
    output.status.code().unwrap_or(1)
}

/// [`run`] with the payload and output sink injected, so tests drive the hook
/// implementation directly without stdin/stdout.
///
/// Hooks deliberately bypass the full `Config::load` (the fast-path contract
/// in `lib.rs`): an unrelated invalid config section must never fail the hook
/// or add stdout noise. The spool retry policy is the only config needed, and
/// it is loaded tolerantly — a malformed config falls back to defaults rather
/// than erroring. The process environment is captured once, here, and
/// threaded down as data.
async fn run_with_payload<W, S>(
    data_dir: Option<PathBuf>,
    args: HookArgs,
    payload: String,
    stdout: &mut W,
    spawn_background_drainer: S,
) -> anyhow::Result<()>
where
    W: std::io::Write,
    S: FnOnce(&Path, Option<&str>) -> std::io::Result<()>,
{
    run_with_payload_in_home(
        data_dir,
        args,
        payload,
        stdout,
        spawn_background_drainer,
        home_dir(),
        RuntimeEnv::from_process(),
    )
    .await
}

/// [`run_with_payload`] with the home directory given, the root that the
/// Antigravity step output and transcript reads are confined to, and the
/// process environment captured by the caller.
async fn run_with_payload_in_home<W, S>(
    data_dir: Option<PathBuf>,
    args: HookArgs,
    payload: String,
    stdout: &mut W,
    spawn_background_drainer: S,
    home: Option<PathBuf>,
    runtime_env: RuntimeEnv,
) -> anyhow::Result<()>
where
    W: std::io::Write,
    S: FnOnce(&Path, Option<&str>) -> std::io::Result<()>,
{
    let agent_kind = AgentKind::from_wire(&args.agent);
    let mut hook_event = HookEvent::parse(&args.event);
    // Even an offer-only handoff lookup can create a project for the
    // provider's temporary workspace. Its child has no interactive recipient.
    if !args.check_capture
        && runtime_env
            .var_os("AI_MEMORY_INTERNAL_PROVIDER")
            .is_some_and(|provider| provider == "cursor")
    {
        write_success_response(stdout, agent_kind, hook_event)?;
        return Ok(());
    }
    let dd = resolve_data_dir_with(data_dir.as_deref(), &runtime_env);
    let spool_policy =
        Config::load_with_runtime_env(Some(&dd.join("config.toml")), Some(dd), runtime_env.clone())
            .unwrap_or_default();
    let max_attempts = hook_spool::MaxAttempts::new(spool_policy.hook_spool.max_attempts);
    // An empty `--server-url` means "not given": the plugin passes its unset
    // option through as "", and the install's configured server applies.
    let mut args = args;
    if args.server_url.trim().is_empty() {
        args.server_url.clone_from(&spool_policy.server_url);
    }
    // As in the script hooks, an execution's explicit id bypasses the shared
    // fallback slot; a native payload id remains authoritative.
    let session_id_pin = runtime_env
        .var_os("AI_MEMORY_SESSION_ID")
        .and_then(|value| value.into_string().ok())
        .filter(|value| !value.trim().is_empty());
    // This is inherited execution context, like AI_MEMORY_RUN_ID, rather
    // than server configuration. Hooks deliberately bypass Config::load, and
    // the captured runtime env (not a fresh global read) makes it injectable
    // for tests, matching invariant #1.
    let external_capture = runtime_env.capture_owner_active();
    // An external-capture run shares its project with the owner's own
    // interactive sessions, so no handoff-delivery front door may consume the
    // baton: every `/handoff` fetch that would otherwise claim (SessionStart,
    // Kimi's UserPromptSubmit, Hermes' pre_llm_call, Grok's PostToolUse) sends
    // `claim=0`, and the server announces the baton as an offer instead,
    // leaving it for an explicit `memory_handoff_accept` (#2148).
    let claim_qs = if external_capture { "&claim=0" } else { "" };
    let delivers_context = (hook_event == HookEvent::SessionStart
        && agent_kind.session_start_injects_handoff())
        || (hook_event == HookEvent::UserPrompt && agent_kind.user_prompt_injects_handoff())
        // Hermes adds a JSON `context` response from every primary-session
        // pre_llm_call to the upcoming turn.
        || (hook_event == HookEvent::UserPrompt
            && agent_kind.json_context_user_prompt_injects_handoff())
        // Claude Code, Codex and Qwen Code answer a "reload context" prompt
        // with the compaction recap in a `UserPromptSubmit` context envelope;
        // that path is context delivery too.
        || (hook_event == HookEvent::UserPrompt && agent_kind.user_prompt_injects_context())
        // Grok delivers the handoff on the first PostToolUse (its SessionStart /
        // UserPromptSubmit stdout is discarded); that path is context delivery
        // too, so external capture must not suppress it.
        || (hook_event == HookEvent::PostToolUse && agent_kind.post_tool_injects_handoff())
        // A subagent start delivers the `[briefing] inject_on_subagent_start`
        // brief.
        || (hook_event == HookEvent::SubagentStart && agent_kind.subagent_start_injects_context())
        // On an Antigravity build without SessionStart, the first turn's
        // PreInvocation delivers the handoff in its place.
        || (agent_kind == AgentKind::AntigravityCli
            && args.event == ANTIGRAVITY_PRE_INVOCATION_EVENT);
    if external_capture && !args.check_capture && !delivers_context {
        // Retiring the fallback session ID is lifecycle housekeeping, not
        // capture. Preserve it even when no event is enqueued.
        if agent_kind == AgentKind::Devin && hook_event == HookEvent::SessionEnd {
            let pinned = session_id_pin.is_some()
                && parse_hook_payload(payload)
                    .is_ok_and(|(_, json)| !payload_has_session_id(&json));
            if !pinned {
                clear_session_id(
                    &resolve_data_dir_with(data_dir.as_deref(), &runtime_env),
                    agent_kind,
                );
            }
        }
        write_success_response(stdout, agent_kind, hook_event)?;
        return Ok(());
    }
    let (mut payload, mut json) = match parse_hook_payload(payload) {
        Ok(parsed) => parsed,
        Err(_) => {
            eprintln!(
                "{}",
                crate::localization::process_diagnostic(
                    "ai-memory hook warning: could not parse event payload as JSON; nothing was captured"
                )
            );
            write_success_response(stdout, agent_kind, hook_event)?;
            return Ok(());
        }
    };
    let session_id_pin = session_id_pin
        .as_deref()
        .filter(|_| !payload_has_session_id(&json));
    // Read before the Hermes shaping below drops `extra` and `profile`.
    // A delegated child's lifecycle belongs to the parent's session: storing
    // it would open a session nothing ever finalizes, and its first turn
    // would claim a handoff meant for the user's next session.
    let hermes_delegated_child = agent_kind == AgentKind::Hermes
        && matches!(
            hook_event,
            HookEvent::SessionStart
                | HookEvent::UserPrompt
                | HookEvent::Stop
                | HookEvent::SessionEnd
        )
        && ai_memory_hooks::hermes_is_delegated_child(&json);
    let hermes_profile = (agent_kind == AgentKind::Hermes)
        .then(|| json.get("profile").and_then(serde_json::Value::as_str))
        .flatten()
        .map(str::to_owned);
    let hermes_user_prompt = hook_event == HookEvent::UserPrompt
        && agent_kind.json_context_user_prompt_injects_handoff()
        && !hermes_delegated_child;
    let hermes_first_prompt = hermes_user_prompt && ai_memory_hooks::hermes_is_first_turn(&json);
    if agent_kind == AgentKind::Hermes
        && ai_memory_hooks::shape_hermes_lifecycle_body(&mut json, hook_event)
    {
        payload = serde_json::to_string(&json)?;
    }
    // Read before any capture rewrite can drop the prompt text.
    let reload_requested = hook_event == HookEvent::UserPrompt
        && ai_memory_hooks::user_prompt_text_for_agent(agent_kind, &json)
            .is_some_and(|prompt| ai_memory_core::compaction_recap::is_reload_request(&prompt));
    // Antigravity's PreInvocation fires before every model call; only
    // invocation zero, the start of a user turn, is a boundary.
    let antigravity = antigravity_boundary(agent_kind, &args.event, &json);
    let runtime_lookup = |key: &str| runtime_env.var_os(key).and_then(|v| v.into_string().ok());
    let event_admits_capture = should_process_hook_event(agent_kind, &args.event, &json)
        && !is_redundant_cursor_copy(
            agent_kind,
            &json,
            super::install_hooks::cursor_native_hooks_installed,
        )
        && !is_dropped_plugin_copy(&args, &json, runtime_lookup)
        && !hermes_delegated_child;
    if !event_admits_capture && !args.check_capture {
        write_success_response(stdout, agent_kind, hook_event)?;
        return Ok(());
    }
    // Only a conversation's first start boundary posts session-start and
    // claims a handoff: the native SessionStart, or on builds without it the
    // first turn's PreInvocation. Every later turn start only recovers the
    // turn's prompts from the transcript (below) and posts no event of its
    // own. A turn start without a conversation id cannot be told from a new
    // conversation, so it does nothing.
    let mut antigravity_turn_only = false;
    if !args.check_capture
        && matches!(
            antigravity,
            AntigravityBoundary::ConversationStart | AntigravityBoundary::TurnStart
        )
    {
        let marker = antigravity_conversation_start_marker(
            &resolve_data_dir_with(data_dir.as_deref(), &runtime_env),
            &json,
            runtime_lookup("AI_MEMORY_RUN_ID").as_deref(),
        );
        let started = match &marker {
            Some(marker) => !claim_conversation_start(marker),
            None => antigravity == AntigravityBoundary::TurnStart,
        };
        if started && antigravity == AntigravityBoundary::ConversationStart {
            write_success_response(stdout, agent_kind, hook_event)?;
            return Ok(());
        }
        antigravity_turn_only = started;
        args.event = if started {
            ANTIGRAVITY_PRE_INVOCATION_EVENT
        } else {
            "session-start"
        }
        .into();
        hook_event = HookEvent::parse(&args.event);
    }
    // Assistant/Stop capture (#196). On an opted-in install
    // (`install-hooks --capture-assistant`), extract the assistant message,
    // sanitize + cap it, and splice the versioned `_ai_memory_assistant` marker
    // into the body. Otherwise just strip any raw assistant field defensively —
    // the field is never persisted until the server-gated opt-in accepts it.
    // Reserialize only when the JSON actually changed, so unrelated events keep
    // byte-exact spool bodies (see `native_hook_accepts_plain_and_bom_prefixed_json`).
    let capture_assistant = if args.capture_assistant {
        let transform = ai_memory_hooks::transform_for_client(&mut json, agent_kind, hook_event);
        if transform.changed {
            payload = serde_json::to_string(&json)?;
        }
        transform.captured
    } else {
        if ai_memory_hooks::strip_assistant_message_raw(&mut json) {
            payload = serde_json::to_string(&json)?;
        }
        false
    };
    // Gemini CLI appends the contents of every `@`-referenced file to the
    // prompt it hands BeforeAgent and AfterAgent. Cut them here, so they never
    // reach the spool, the wire or a log, whatever `ignore_paths` says about
    // those files.
    if ai_memory_hooks::strip_gemini_prompt_expansion(agent_kind, &mut json) {
        payload = serde_json::to_string(&json)?;
    }
    if ai_memory_hooks::cap_lifecycle_body_for_client(&mut json, hook_event) {
        payload = serde_json::to_string(&json)?;
    }
    if agent_kind == AgentKind::AntigravityCli
        && ai_memory_hooks::enrich_antigravity_step_output(&mut json, hook_event, home.as_deref())
    {
        payload = serde_json::to_string(&json)?;
    }
    let antigravity_clear = (agent_kind == AgentKind::AntigravityCli
        && hook_event == HookEvent::SessionStart
        && runtime_lookup(MANAGED_RUN_ENV).is_some())
    .then(|| antigravity_clear_source(home.as_deref(), &json))
    .flatten();
    if let Some(source) = &antigravity_clear
        && let Some(body) = json.as_object_mut()
    {
        body.insert("source".into(), source.as_str().into());
        payload = serde_json::to_string(&json)?;
    }
    // The Codex hook supplies the label from the local index, never from stdin.
    if agent_kind == AgentKind::Codex
        && json
            .as_object_mut()
            .and_then(|body| body.remove(ai_memory_hooks::session_name::MARKER))
            .is_some()
    {
        payload = serde_json::to_string(&json)?;
    }
    let (payload_cwd, canonical_session_id) = hook_context(&args.agent, &json);
    let reported_cwd = reported_command_cwd(agent_kind, &json);
    // Hermes reports its own process cwd on every event, which for a gateway
    // is wherever the gateway started. In a gateway the directory Hermes
    // recorded for the session replaces it. Without one, the session's
    // directory is `terminal.cwd`, which Hermes exports to hooks as
    // `TERMINAL_CWD`; a gateway's other profiles route by a marker in their
    // own Hermes home instead. A tool event can still move to
    // another checkout its own absolute locations prove (below).
    let payload_cwd = match (agent_kind == AgentKind::Hermes)
        .then(|| {
            hermes_recorded_cwd(&runtime_env, hermes_profile.as_deref(), &json)
                .or_else(|| hermes_terminal_cwd(&runtime_env, hermes_profile.as_deref()))
                .or_else(|| hermes_profile_marker_cwd(&runtime_env, hermes_profile.as_deref()))
        })
        .flatten()
    {
        Some(cwd) => {
            if let Some(object) = json.as_object_mut() {
                object.insert("cwd".into(), cwd.clone().into());
                payload = serde_json::to_string(&json)?;
            }
            Some(cwd)
        }
        None => payload_cwd,
    };
    let tool_event = is_tool_event(&args.event);
    // Codex reports a tool call's `workdir` as the event's cwd. One that sits
    // in no checkout routes by the session's directory instead (below).
    let payload_cwd = match payload_cwd.as_deref().and_then(|cwd| {
        (agent_kind == AgentKind::Codex && tool_event)
            .then(|| {
                codex_session_cwd_for_tool(cwd, || runtime_env.process_cwd().map(Path::to_path_buf))
            })
            .flatten()
    }) {
        Some(cwd) => {
            if let Some(object) = json.as_object_mut() {
                object.insert("cwd".into(), cwd.clone().into());
                payload = serde_json::to_string(&json)?;
            }
            Some(cwd)
        }
        None => payload_cwd,
    };
    // Some harnesses report a cwd other than where the tool ran: a subagent's
    // parent session (#932), or Hermes' own process cwd while its tools take
    // a per-call `workdir`/`path` (#1199). A recognized absolute location may
    // select that checkout, but only when every path proves the same
    // repository/marker boundary. This must precede capture policy and
    // server-profile resolution so the destination's privacy and credentials
    // remain authoritative.
    let tool_routing_cwd = payload_cwd.as_deref().and_then(|cwd| {
        tool_event
            .then(|| tool_location_routing_cwd(agent_kind, &json, cwd))
            .flatten()
    });
    if let Some(cwd) = tool_routing_cwd.as_deref()
        && let Some(object) = json.as_object_mut()
    {
        // `HookEnvelope` deliberately gives the native body cwd precedence
        // over the query fallback. Stamp the proven destination into that
        // canonical field too, or a URL-only reroute would be cosmetic.
        object.insert("cwd".into(), cwd.into());
        payload = serde_json::to_string(&json)?;
    }
    let policy_cwd = tool_routing_cwd.or(payload_cwd);
    let inspection_cwd = policy_cwd.as_deref().map(lexical_capture_cwd);
    // Relative arguments name files where the command ran, which can differ
    // from the directory the event routes by; see `reported_command_cwd`.
    let command_inspection_cwd = reported_cwd
        .as_deref()
        .map(lexical_capture_cwd)
        .filter(|cwd| inspection_cwd.as_deref() != Some(cwd.as_str()));
    let policy = policy_cwd.as_deref().map(capture_policy);
    let decision = policy.as_ref().filter(|_| tool_event).map(|policy| {
        let agent = AgentKind::from_wire(&args.agent);
        let own_marker = policy_cwd.as_deref().and_then(crate::marker::find_marker);
        let inspect_from = |inspection_cwd: &str| {
            let decision = policy.inspect(agent, &json, inspection_cwd);
            // Another checkout's `ignore_paths` protect its files from a call
            // made here too (`cat ../other/secret.env`).
            if decision.protocol().disposition() == CaptureDisposition::Drop {
                return decision;
            }
            match foreign_capture_decision(agent, &json, inspection_cwd, own_marker.as_deref()) {
                Some(foreign) => decision.stricter(foreign),
                None => decision,
            }
        };
        let decision = inspect_from(inspection_cwd.as_deref().unwrap_or(""));
        match command_inspection_cwd.as_deref() {
            Some(command_cwd) if decision.protocol().disposition() != CaptureDisposition::Drop => {
                decision.stricter(inspect_from(command_cwd))
            }
            _ => decision,
        }
    });
    let dd = resolve_data_dir_with(data_dir.as_deref(), &runtime_env);
    // Precedence: an explicit flag (tests, one-off runs) wins; otherwise the
    // persisted per-install mode; otherwise the historical default.
    let capture_mode = args.capture_mode.map_or_else(
        || persisted_capture_mode(&dd),
        crate::cli::CaptureModeArg::mode,
    );
    let route = resolve_hook_route(&dd, policy_cwd.as_deref(), || std::env::current_dir().ok());
    let marker_present = marker_present(policy_cwd.as_deref());
    let routing_valid = routing_valid(policy_cwd.as_deref());
    let admits_capture = repository_admits_capture(capture_mode, marker_present);
    if args.check_capture {
        let protocol = decision.as_ref().map(|decision| decision.protocol());
        let scope = policy_cwd.as_deref().map(|cwd| {
            hook_scope(
                cwd,
                args.project_strategy
                    .and_then(crate::cli::ProjectStrategyArg::baked),
            )
        });
        let scope_resolution = match scope.as_ref() {
            None => "unavailable",
            Some(scope) if !scope.is_inspectable() => "unavailable",
            Some(scope) if scope.is_partial() => "partial",
            Some(scope) if scope.is_explicit() => "explicit",
            Some(_) => "server-derived",
        };
        let policy_admits_capture = admits_capture
            && routing_valid
            && event_admits_capture
            && !matches!(route, HookRoute::Rejected { .. })
            && scope_resolution != "partial"
            && scope_resolution != "unavailable"
            && protocol.is_none_or(|p| p.disposition() != CaptureDisposition::Drop);
        let mut output = serde_json::json!({
            "capture_mode": capture_mode,
            "marker_present": marker_present,
            "admits_capture": admits_capture && !external_capture,
            "policy_admits_capture": policy_admits_capture,
            "event_admits_capture": event_admits_capture,
            "scope": scope,
            "scope_resolution": scope_resolution,
            "version": protocol.map_or(1, |protocol| protocol.version()),
            "policy_state": protocol.map_or(PolicyState::Inactive, |protocol| protocol.policy_state()),
            "tool_family": protocol.map_or(ai_memory_hooks::ToolFamily::Unknown, |protocol| protocol.tool_family()),
            "path_count": protocol.map_or(0, |protocol| protocol.path_count()),
            "disposition": protocol.map_or(CaptureDisposition::Keep, |protocol| protocol.disposition()),
            "extraction_state": protocol.map_or(ai_memory_hooks::ExtractionState::NotApplicable, |protocol| protocol.extraction_state()),
            "server_profile": route.profile_name().map(ProfileName::as_str),
            "server_resolution": route.resolution(),
        });
        if external_capture {
            output["external_capture"] = true.into();
        }
        writeln!(stdout, "{output}")?;
        return Ok(());
    }
    // #2122: a generated plugin that forwards a `server = "<profile>"`
    // repository to the native hook (instead of dropping it) passes the profile
    // name it read from the marker as `--expected-profile`. Our own route
    // resolution must land on exactly that profile; anything else — the install
    // default, a refusal, or a different profile — means the two marker walks
    // diverged, so fail closed and emit nothing rather than deliver a routed
    // repository to the wrong server (the same emit-nothing posture a refused
    // profile below takes).
    if let Some(expected_raw) = args.expected_profile.as_deref() {
        let resolved_as_expected = matches!(
            &route,
            HookRoute::Profile(resolved)
                if crate::server_profiles::ProfileName::parse(expected_raw)
                    .is_some_and(|expected| expected == resolved.name)
        );
        if !resolved_as_expected {
            eprintln!(
                "{}",
                crate::localization::process_diagnostic(&format!(
                    "ai-memory hook: this repository did not resolve to the expected \
                     server profile `{expected_raw}`; nothing was captured or injected"
                ))
            );
            // The agent's empty success envelope — never a handoff, never a
            // capture — exactly as the refused-profile branch below emits.
            write_success_response(stdout, agent_kind, hook_event)?;
            return Ok(());
        }
    }
    // #992: a marker that selects a server profile which does not resolve
    // emits nothing — not the event, not a handoff fetch, not a backfill.
    // Delivering to the install default instead would hand one team's
    // capture to another team's server.
    let profile = match route {
        HookRoute::InstallDefault => None,
        HookRoute::Profile(resolved) => Some(resolved),
        HookRoute::Rejected { name, reason } => {
            eprintln!(
                "{}",
                crate::localization::process_diagnostic(&format!(
                    "ai-memory hook warning: this repository's marker selects server profile {}, \
                 which was refused ({}); the event was dropped",
                    name.as_ref()
                        .map_or_else(|| "<invalid>".to_owned(), |n| format!("`{n}`")),
                    reason.as_str()
                ))
            );
            write_success_response(stdout, agent_kind, hook_event)?;
            return Ok(());
        }
    };
    // #446: under allowlist mode a repository that never opted in emits
    // nothing. This sits outside the `tool_event` path on purpose — `decision`
    // is `None` for UserPromptSubmit, SessionStart/End and Stop, so gating via
    // `CaptureDisposition` alone would still spool prompt text from an
    // opted-out repository while reporting it as excluded.
    if !admits_capture || !routing_valid {
        write_success_response(stdout, agent_kind, hook_event)?;
        return Ok(());
    }
    // Read before a metadata-only rewrite drops the payload's own fields.
    let subagent_payload = payload_is_subagent(&json);
    let native_tool_key = native_tool_ingest_key(agent_kind, hook_event, &json);
    let mut metadata_only = false;
    let mut payload_dirty = false;
    if let Some(decision) = decision {
        match decision.protocol().disposition() {
            CaptureDisposition::Drop => {
                write_success_response(stdout, agent_kind, hook_event)?;
                return Ok(());
            }
            CaptureDisposition::MetadataOnly => {
                json = metadata_only_body(
                    canonical_session_id.as_deref(),
                    policy_cwd.as_deref(),
                    &decision,
                );
                payload = serde_json::to_string(&json)?;
                metadata_only = true;
            }
            CaptureDisposition::Keep => {
                let claim = decision.protocol().policy_state() != PolicyState::Inactive;
                let file = (hook_event == HookEvent::PostToolUse)
                    .then(|| {
                        inspection_cwd
                            .as_deref()
                            .and_then(|cwd| file_path_field(agent_kind, &json, cwd))
                    })
                    .flatten();
                if (claim || file.is_some())
                    && let Some(object) = json.as_object_mut()
                {
                    if claim {
                        object.insert(
                            "_ai_memory_capture".into(),
                            serde_json::to_value(decision.protocol())?,
                        );
                    }
                    if let Some(file) = file {
                        object.insert(FILE_FIELD_KEY.into(), file);
                    }
                    payload_dirty = true;
                }
            }
        }
    }

    let qs = policy_cwd.as_deref().map_or_else(
        || {
            cwd_query_suffix(
                &args.agent,
                &json,
                args.project_strategy.and_then(|s| s.baked()),
            )
        },
        |cwd| marker_query_suffix(cwd, args.project_strategy.and_then(|s| s.baked())),
    );
    if !external_capture
        && agent_kind == AgentKind::Codex
        && hook_event == HookEvent::Stop
        && json.get("_ai_memory_capture").is_none()
        && let Some(home) = home.as_deref()
        && let Some(session_id) = json.get("session_id").and_then(serde_json::Value::as_str)
        && Some(session_id) == canonical_session_id.as_deref()
        && let Some(name) = ai_memory_hooks::session_name::codex_marker(
            &super::agent_plugins::codex_home(home, &|key| runtime_env.var_os(key)),
            session_id,
            &spool_policy.sanitize,
        )
    {
        json[ai_memory_hooks::session_name::MARKER] = name;
        payload = serde_json::to_string(&json)?;
    }
    let mut live_batch = None;
    // Claude Code runs hooks inside subagents too, tagging their events with
    // `agent_id` while `transcript_path` still names the main session's
    // transcript (<https://code.claude.com/docs/en/hooks>, "Hooks in
    // subagents"). The router may drop such an event, so it must not move the
    // main transcript's cursor: the main conversation's next event reads the
    // same lines (#2034).
    let claude_subagent_event = agent_kind == AgentKind::ClaudeCode
        && json
            .get("agent_id")
            .and_then(|value| value.as_str())
            .is_some_and(|id| !id.trim().is_empty());
    if matches!(
        args.event.as_str(),
        "post-tool-use" | "stop" | "pre-compact" | "session-end"
    ) && !claude_subagent_event
    {
        live_batch = compute_live_calls(
            agent_kind,
            &json,
            canonical_session_id.as_deref(),
            &runtime_env,
            home.as_deref(),
            &dd,
            &format!(
                "{}\n{qs}\n{}",
                profile
                    .as_ref()
                    .map_or(args.server_url.as_str(), |p| p.url.as_str()),
                canonical_session_id.as_deref().unwrap_or_default()
            ),
        );
        if let Some(batch) = &live_batch
            && !batch.calls.is_empty()
            && let Some(object) = json.as_object_mut()
        {
            object.insert(
                "_ai_memory_usage_calls".into(),
                serde_json::to_value(&batch.calls)?,
            );
            payload_dirty = true;
        }
    }

    // Junie may omit the ID on SessionEnd. Resolve the fallback only once
    // so a concurrent SessionStart cannot change which journal we read
    // between measuring usage and building the hook URL.
    let query_id = query_session_id(&dd, &args.agent, &args.event, &json, session_id_pin);
    // Token-usage visibility (docs: token-cost tracking): at session-end for
    // transcript-based agents (Claude Code, Codex, Junie) and at both stop and
    // session-end for Antigravity CLI (which reads the small cached statusLine
    // snapshot, since Antigravity has no conversation-end event). Spliced the
    // same way `_ai_memory_capture` is above, so it rides the existing
    // POST/spool/retry path with no new wire format.
    if (args.event == "session-end"
        || (agent_kind == AgentKind::AntigravityCli && args.event == "stop"))
        && let Some(usage) = compute_session_usage(
            agent_kind,
            &json,
            canonical_session_id.as_deref().or(query_id.as_deref()),
            &runtime_env,
            home.as_deref(),
            &dd,
        )
        && let Some(object) = json.as_object_mut()
    {
        object.insert(
            "_ai_memory_usage".into(),
            serde_json::json!({
                "input_tokens": usage.input_tokens,
                "output_tokens": usage.output_tokens,
                "cache_write_tokens": usage.cache_write_tokens,
                "cache_read_tokens": usage.cache_read_tokens,
                "model": usage.model,
            }),
        );
        payload = serde_json::to_string(&json)?;
    }

    // `GET /handoff` claims the newest open baton in whatever project the
    // server resolves. With no cwd the request names none, and the server
    // falls back to its default or the caller's last active project, so an
    // unscoped claim could consume another repository's handoff. Without a
    // resolved directory the handoff stays open for `memory_handoff_accept`.
    let handoff_scoped = policy_cwd.is_some();
    let spool = hook_spool::spool_dir(&dd);
    let mut incremental_background_drain = false;
    let session_qs = session_id_query_suffix(query_id.as_deref());
    // The lineage rides with the managed-run id: every request this
    // invocation makes (`POST /hook` and each `GET /handoff`) carries both.
    let managed_qs = format!(
        "{}{}",
        managed_run_query_suffix_with(runtime_lookup, policy_cwd.as_deref()),
        lineage_query_suffix_with(runtime_lookup, &mut std::io::stderr()),
    );
    let session_origin_qs = session_origin_query_suffix_with(runtime_lookup);
    let auto_handoff_qs = auto_handoff_query_suffix_with(runtime_lookup);
    let hook_qs = format!("{qs}{session_qs}{managed_qs}{session_origin_qs}{auto_handoff_qs}");

    // Spool THIS event — an instant local write, never the network. The auth
    // mode is decided without a round-trip: a static bearer is stored inline;
    // otherwise a present OIDC token marks the event `oidc` (resolved +
    // refreshed at drain time); otherwise anonymous.
    // #552 / #3521: the bearer is no longer rendered onto the hook's command
    // line, so fall back to `AI_MEMORY_AUTH_TOKEN` from the captured
    // environment (for example when a sandbox hides the host data dir, or a
    // plugin passes it explicitly) and then to `<data_dir>/auth-token` written
    // by `install-hooks --apply`. An explicit `--auth-token` still wins over
    // both, matching the documented hook precedence.
    let flag_token = args
        .auth_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty());
    let env_token = runtime_env.auth_token();
    let persisted_token = crate::config::read_hook_auth_token(&dd);
    let install_token = flag_token.or(env_token).or(persisted_token.as_deref());
    // A profile carries its own URL and token and never falls back to the
    // install's credentials or to OIDC: `auth.json` belongs to the install
    // default, and presenting it to a profile's server would leak it across
    // servers.
    let (base, effective_token, profile_name) = match &profile {
        Some(profile) => (
            profile.url.as_str(),
            Some(profile.token.as_str()),
            Some(profile.name.as_str()),
        ),
        None => (args.server_url.trim_end_matches('/'), install_token, None),
    };

    let oidc_present = effective_token.is_none()
        && OidcToken::load(&dd.join("auth.json"))
            .ok()
            .flatten()
            .is_some();
    // Append the opt-in capture flag outside the marker query so the server can
    // gate on it (#196). Only present when a valid protocol was actually spliced
    // into this event's body, so the flag and the marker always travel together.
    let mut capture_qs = if capture_assistant {
        "&capture_assistant=1"
    } else {
        ""
    };
    // Idempotency key: minted ONCE here and baked into the spooled URL, so
    // every retry of this entry re-sends the same key. The server claims it
    // atomically with the observation row and skips replays whose previous
    // delivery succeeded but whose response was lost — closing the
    // conservative-retry duplication vector. Older servers ignore the param.
    if !external_capture {
        // Antigravity's prompts (and, under `--capture-assistant` on a turn
        // checkpoint `Stop`, its final `PLANNER_RESPONSE` reply; #2581) exist
        // only in its transcript. Reading here keeps both behind the allowlist,
        // routing, `--check-capture`, and `--expected-profile` gates (Row 28).
        let want_antigravity_reply = args.capture_assistant
            && !capture_assistant
            && agent_kind == AgentKind::AntigravityCli
            && hook_event == HookEvent::Stop
            && !antigravity_turn_only
            && ai_memory_hooks::antigravity::stop_is_turn_checkpoint(&json);
        let mut antigravity_prompts = (agent_kind == AgentKind::AntigravityCli
            && (antigravity_turn_only
                || matches!(hook_event, HookEvent::SessionStart | HookEvent::Stop)))
        .then(|| {
            let extra_roots = antigravity_extra_transcript_roots(&dd, &runtime_env);
            antigravity_transcript_prompt_events(
                &dd,
                home.as_deref(),
                &json,
                extra_roots,
                want_antigravity_reply,
                hook_event == HookEvent::Stop
                    && !antigravity_turn_only
                    && !metadata_only
                    && json.get("_ai_memory_usage").is_none()
                    && ai_memory_hooks::antigravity_conversation_id(&json)
                        == canonical_session_id.as_deref(),
            )
        })
        .flatten();
        if let Some(usage) = antigravity_prompts
            .as_mut()
            .and_then(|prompts| prompts.usage.take())
        {
            json["_ai_memory_usage"] = usage;
            payload_dirty = true;
        }
        let mut pending_stop_cursor: Option<PendingStopCursor> = None;
        if want_antigravity_reply
            && let Some(prompts) = antigravity_prompts.as_mut()
            && let Some(reply) = prompts.reply.take()
        {
            let (reply_step, reply_line_offset) = (reply.step_index, reply.line_offset);
            if let Some(object) = json.as_object_mut() {
                object.insert("last_assistant_message".into(), reply.text.into());
            }
            let transform =
                ai_memory_hooks::transform_for_client(&mut json, agent_kind, hook_event);
            if transform.changed {
                payload = serde_json::to_string(&json)?;
            }
            if transform.captured {
                capture_qs = "&capture_assistant=1";
                pending_stop_cursor = Some(PendingStopCursor {
                    cursor_path: prompts.cursor_path.clone(),
                    full_cursor: prompts.cursor.clone(),
                    reply_step,
                    prior_reply_step: prompts.prior_last_reply_step,
                    prior_reply_offset: prompts.prior_reply_offset,
                    reply_line_offset,
                });
            } else {
                prompts.cursor.last_reply_step = prompts.prior_last_reply_step;
                prompts.cursor.reply_offset = prompts.prior_reply_offset;
            }
        }
        let spool_prompt_entries = |events: Vec<(String, String)>| -> bool {
            let mut spooled = true;
            for (ingest_key, body) in events {
                let url = format!(
                    "{base}/hook?event=user-prompt&agent={}{hook_qs}&ingest_key={ingest_key}",
                    args.agent
                );
                let entry = hook_spool::entry_for(url, body, effective_token, oidc_present)
                    .routed_to(profile_name);
                if let Err(error) =
                    hook_spool::enqueue_with_config(&spool, &entry, Some(&spool_policy))
                {
                    spooled = false;
                    // The rest would be refused too, each after a synced write.
                    if hook_spool::is_at_capacity(&error) {
                        break;
                    }
                }
            }
            if !spooled {
                eprintln!(
                    "{}",
                    crate::localization::process_diagnostic(
                        "ai-memory hook warning: failed to spool an Antigravity prompt; it is retried on the next turn"
                    )
                );
            }
            spooled
        };
        let mut stop_prompts_spooled = true;
        if hook_event == HookEvent::Stop
            && let Some(prompts) = antigravity_prompts.take()
        {
            stop_prompts_spooled = spool_prompt_entries(prompts.events);
            // When no reply marker is riding on the Stop entry, persist the
            // prompt cursor right away; when a reply marker IS riding on Stop,
            // defer persisting `last_reply_step` until the Stop entry spools.
            if stop_prompts_spooled && pending_stop_cursor.is_none() {
                store_antigravity_transcript_cursor(&prompts.cursor_path, &prompts.cursor);
            }
        }
        if !antigravity_turn_only {
            if !metadata_only
                && matches!(hook_event, HookEvent::PostToolUse | HookEvent::PreToolUse)
            {
                let client_sanitizer = ai_memory_core::Sanitizer::new(&spool_policy.sanitize)
                    .unwrap_or_else(|_| ai_memory_core::Sanitizer::builtin());
                if ai_memory_hooks::compact_tool_payload_for_client(
                    &mut json,
                    agent_kind,
                    hook_event,
                    &client_sanitizer,
                ) {
                    payload_dirty = true;
                }
            }
            if payload_dirty {
                payload = serde_json::to_string(&json)?;
            }
            let ingest_key =
                native_tool_key.unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
            let event_url = hook_url(
                base,
                &format!(
                    "/hook?event={}&agent={}{}{}&ingest_key={ingest_key}",
                    args.event, args.agent, hook_qs, capture_qs
                ),
            );
            let entry =
                hook_spool::entry_for(event_url, payload.clone(), effective_token, oidc_present)
                    .routed_to(profile_name);
            // A spool that is full, or that the hook may not write (a
            // sandboxed harness, #2952), still gets the event delivered once,
            // directly. The exception is a `Stop` carrying an Antigravity reply
            // whose prompts the full spool also refused: no cursor is stored
            // then, so a later `Stop` sends the prompts and this reply again,
            // and a reply sent now would arrive twice and ahead of its prompt.
            let queued = match hook_spool::enqueue_with_config(&spool, &entry, Some(&spool_policy))
            {
                Ok(()) => true,
                Err(error)
                    if !stop_prompts_spooled
                        && pending_stop_cursor.is_some()
                        && hook_spool::is_at_capacity(&error) =>
                {
                    false
                }
                Err(_) => {
                    hook_spool::deliver_unspooled(&entry, &dd, UNSPOOLED_DELIVERY_TIMEOUT).await
                }
            };
            if !queued {
                eprintln!(
                    "{}",
                    crate::localization::process_diagnostic(
                        "ai-memory hook warning: failed to spool lifecycle event; capture for this event was skipped"
                    )
                );
                if stop_prompts_spooled && let Some(pending) = pending_stop_cursor.take() {
                    let mut rollback_cursor = pending.full_cursor;
                    // The reader returns only replies past the last step, so one
                    // at or below it means the transcript was rewritten or
                    // switched, and the old step could hide this reply and the
                    // next ones.
                    rollback_cursor.last_reply_step = pending
                        .prior_reply_step
                        .filter(|last| pending.reply_step.is_none_or(|step| step > *last));
                    rollback_cursor.reply_offset = Some(
                        pending
                            .prior_reply_offset
                            .unwrap_or(0)
                            .min(pending.reply_line_offset),
                    );
                    store_antigravity_transcript_cursor(&pending.cursor_path, &rollback_cursor);
                }
            } else {
                if let Some(batch) = live_batch.take() {
                    batch.commit();
                }
                if stop_prompts_spooled && let Some(pending) = pending_stop_cursor.take() {
                    store_antigravity_transcript_cursor(&pending.cursor_path, &pending.full_cursor);
                }
            }
        }
        if let Some(prompts) = antigravity_prompts
            && spool_prompt_entries(prompts.events)
        {
            store_antigravity_transcript_cursor(&prompts.cursor_path, &prompts.cursor);
        }
        // ZCode is intentionally absent here: it has no SessionEnd and fires Stop
        // per turn, so its stored id is cleared by `finalize-session` (or
        // overwritten by the next session-start), never by a hook event.
        if AgentKind::from_wire(&args.agent) == AgentKind::Devin
            && args.event == "session-end"
            && session_id_pin.is_none()
        {
            clear_session_id(&dd, AgentKind::Devin);
        }

        // Mid-session catch-up: per-event hooks only enqueue, so a heavy session
        // can outpace the boundary-only drain. Once a `post-tool-use` backlog
        // crosses the threshold, hand it to the same long-budget detached
        // drainer used at boundaries. A 250 ms inline attempt proved too short
        // on loaded macOS hosts and could leave every later threshold attempt
        // timing out too (#1744). Zero kills detached children, so it retains a
        // tightly bounded in-process pass.
        if should_incremental_drain(
            &args.event,
            hook_spool::spool_len(&spool),
            incremental_drain_threshold(&runtime_env),
        ) {
            if agent_kind == AgentKind::Zero {
                let budget = Duration::from_millis(250);
                let _ = hook_spool::drain_exclusive_with_live_token(
                    &spool,
                    &dd,
                    budget,
                    budget,
                    hook_spool::DrainLockWait::NoWait,
                    install_token,
                    max_attempts,
                )
                .await;
            } else {
                incremental_background_drain = true;
            }
        }

        // session-start: if this checkout has never had the one-time boot backfill
        // attempted, spawn it detached. It self-gates (config opt-out, empty-store
        // check) and records the attempt, so this is at most one extra process the
        // first time a project is opened after installing hooks — never inline, so
        // the SessionStart budget is untouched. Best-effort; a spawn failure must
        // not affect session start.
        if args.event == "session-start"
            && let Ok(trigger_cwd) = std::env::current_dir()
            && !super::backfill::sentinel_path(&dd, &trigger_cwd).exists()
            && let Some(backfill_claim) = super::backfill::claim_inflight(&dd, &trigger_cwd)
        {
            let target = match profile_name {
                Some(name) => hook_drain_process::BackfillTarget::Profile(name),
                None => hook_drain_process::BackfillTarget::ServerUrl(base),
            };
            if hook_drain_process::spawn_backfill(&dd, target, backfill_claim.as_str()).is_err() {
                super::backfill::release_inflight(&dd, &trigger_cwd, &backfill_claim);
            }
        }
    }

    // session-start: drain any backlog (e.g. from a previous session that ended
    // abruptly), then fetch + inject the pending handoff for the resuming agent.
    if args.event == "session-start" {
        if !external_capture {
            let _ = hook_spool::drain_exclusive_within_budget_with_live_token(
                &spool,
                &dd,
                start_drain_budget(),
                drain_event_timeout(),
                install_token,
                max_attempts,
            )
            .await;
        }
        // Only fetch the handoff for agents that inject the session-start
        // hook's stdout as context. Grok ignores it, so fetching here would
        // consume the handoff server-side (the GET is destructive) and then
        // discard the result — silently losing it. Those agents recover the
        // handoff on demand via the MCP `memory_handoff_accept` tool.
        // A compaction's SessionStart is not a new session: claiming a
        // handoff, a recovery snapshot or the brief again would spend the
        // tight room the compaction left on the startup packet, and would
        // consume a baton mid-session. A verified agent gets the session
        // anchor instead; every other one, and an unavailable anchor, gets
        // the normal empty reply.
        if is_compaction_session_start(&json) {
            if injects_compaction_anchor(agent_kind, &json)
                && let Some(session_id) = canonical_session_id.as_deref()
            {
                let client = build_client();
                let bearer = hook_spool::resolve_bearer(&client, &dd, effective_token).await;
                let url = anchor_url(base, &args.agent, session_id);
                if let Some(anchor) =
                    get_handoff(&client, &url, bearer.as_deref(), handoff_timeout())
                        .await
                        .filter(|body| body.starts_with(ANCHOR_HEADER))
                {
                    let envelope = session_start_handoff_envelope(agent_kind, anchor);
                    writeln!(stdout, "{envelope}")?;
                    return Ok(());
                }
            }
        } else if agent_kind.session_start_injects_handoff() && !handoff_scoped {
            eprintln!(
                "{}",
                crate::localization::process_diagnostic(
                    "ai-memory hook warning: the event named no project directory, so no handoff \
                 was fetched; recover a pending one with memory_handoff_accept"
                )
            );
        } else if agent_kind.session_start_injects_handoff() && handoff_scoped {
            if agent_kind == AgentKind::ClaudeCode
                && let Some(cwd) = policy_cwd.as_deref()
            {
                record_project_brief_state(
                    &project_brief_state_path(
                        &dd,
                        &args.agent,
                        canonical_session_id.as_deref(),
                        policy_cwd.as_deref(),
                    ),
                    &marker_query_suffix_without_briefing(
                        cwd,
                        args.project_strategy.and_then(|s| s.baked()),
                    ),
                );
            }
            let client = build_client();
            let bearer = hook_spool::resolve_bearer(&client, &dd, effective_token).await;
            let mut native_session_qs = canonical_session_id.as_deref().map_or_else(
                || session_qs.clone(),
                |session_id| format!("&session_id={}", url_encode(session_id)),
            );
            if let Some(source) = &antigravity_clear {
                native_session_qs.push_str("&source=");
                native_session_qs.push_str(&url_encode(source));
            }
            // Hook-driven workstream attach (#2113) is Claude-only for now and
            // needs the host-computed repository fingerprints the server cannot
            // derive. Compute them only here, on the once-per-session SessionStart
            // fetch, never on the per-event hot path (they shell out to git).
            let attach_fp_qs = if !external_capture
                && managed_qs.is_empty()
                && agent_kind == AgentKind::ClaudeCode
                && ai_memory_hooks::agent_from_payload(&json) != Some(AgentKind::Cursor)
            {
                policy_cwd
                    .as_deref()
                    .map(|cwd| attach_fingerprint_suffix_with_home(cwd, home.as_deref()))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let handoff_url = hook_url(
                base,
                &format!(
                    "/handoff?agent={}{qs}{managed_qs}{native_session_qs}{claim_qs}{attach_fp_qs}",
                    args.agent
                ),
            );
            if let Some(handoff) =
                get_handoff(&client, &handoff_url, bearer.as_deref(), handoff_timeout()).await
            {
                let (backfill_candidate, handoff) = extract_backfill_marker(&handoff);
                if let Some(candidate) = &backfill_candidate {
                    dispatch_backfill_close(
                        candidate,
                        &runtime_env,
                        home.as_deref(),
                        &dd,
                        &args.server_url,
                        effective_token,
                        oidc_present,
                    );
                }
                if matches!(agent_kind, AgentKind::KiroCli | AgentKind::IbmBob) {
                    // Kiro v2/v3 and IBM Bob consume SessionStart stdout
                    // verbatim and define no wrapper envelope.
                    writeln!(stdout, "{handoff}")?;
                } else {
                    let envelope = session_start_handoff_envelope(agent_kind, handoff);
                    writeln!(stdout, "{envelope}")?;
                }
                return Ok(());
            }
        }
    }

    // subagent-start: a repository that opted into `[briefing]
    // inject_on_subagent_start` gives each subagent its project brief, for
    // agents whose `SubagentStart` hook injects context. A subagent runs
    // inside its parent's session, so the brief comes from the read-only
    // `/brief`, never from `/handoff`, whose fetch would claim the parent's
    // baton; a server that predates `/brief` answers 404 and the subagent
    // gets the `{}` it always got. Cursor also runs these hook settings, and
    // its handling of this envelope is unverified, so a Cursor payload gets
    // nothing.
    if hook_event == HookEvent::SubagentStart
        && agent_kind.subagent_start_injects_context()
        && ai_memory_hooks::agent_from_payload(&json) != Some(AgentKind::Cursor)
        && let Some(cwd) = policy_cwd.as_deref()
        && marker_requests_subagent_briefing(cwd)
    {
        let client = build_client();
        let bearer = hook_spool::resolve_bearer(&client, &dd, effective_token).await;
        let brief_url = format!(
            "{base}/brief?agent={}{}",
            args.agent,
            marker_query_suffix_for_subagent_brief(
                cwd,
                args.project_strategy.and_then(|s| s.baked())
            )
        );
        if let Some(brief) =
            get_handoff(&client, &brief_url, bearer.as_deref(), handoff_timeout()).await
        {
            writeln!(stdout, "{}", subagent_start_brief_envelope(&brief))?;
            return Ok(());
        }
    }

    // "reload context": a recap of the window the last compaction dropped.
    // Claude Code and Codex add the UserPromptSubmit envelope to this turn.
    // Cursor runs Claude Code's settings too; its handling of this envelope
    // is unverified, so a Cursor payload gets nothing. Drain first so the
    // latest pre-compact boundary is stored before the recap reads it.
    if reload_requested
        && agent_kind.user_prompt_injects_context()
        && ai_memory_hooks::agent_from_payload(&json) != Some(AgentKind::Cursor)
        && let Some(session_id) = canonical_session_id.as_deref()
    {
        if !external_capture {
            let _ = hook_spool::drain_exclusive_within_budget_with_live_token(
                &spool,
                &dd,
                start_drain_budget(),
                drain_event_timeout(),
                install_token,
                max_attempts,
            )
            .await;
        }
        let client = build_client();
        let bearer = hook_spool::resolve_bearer(&client, &dd, effective_token).await;
        let budget = (agent_kind == AgentKind::Codex).then_some(CODEX_RECAP_BUDGET);
        let url = recap_url(base, &args.agent, session_id, budget);
        if let Some(recap) = get_handoff(&client, &url, bearer.as_deref(), handoff_timeout()).await
        {
            writeln!(stdout, "{}", user_prompt_context_envelope(&recap))?;
            return Ok(());
        }
    }
    // Grok discards an allowing UserPromptSubmit's output, so the request
    // waits for the session's next tool result (below).
    if reload_requested && agent_kind.post_tool_injects_handoff() && !subagent_payload {
        mark_recap_pending(&recap_pending_path(
            &dd,
            &args.agent,
            canonical_session_id.as_deref(),
            policy_cwd.as_deref(),
        ));
    }
    if hook_event == HookEvent::SessionEnd && agent_kind.post_tool_injects_handoff() {
        let _ = fs::remove_file(recap_pending_path(
            &dd,
            &args.agent,
            canonical_session_id.as_deref(),
            policy_cwd.as_deref(),
        ));
    }

    // user-prompt: agents whose SessionStart stdout is discarded AND whose
    // UserPromptSubmit stdout is injected (Kimi Code) receive the handoff
    // here. Grok discards both, so it must not take this path: the GET
    // accepts the handoff. The payload carries the native session id when
    // available, so the destructive GET can also link the managed run to the
    // native session, same as session-start does.
    // The installed kimi hook passes the script stem (`user-prompt-submit`)
    // while the legacy shell path posts `user-prompt`; HookEvent::parse
    // canonicalizes both (and the snake/native spellings) to UserPrompt.
    if HookEvent::parse(&args.event) == HookEvent::UserPrompt
        && AgentKind::from_wire(&args.agent).user_prompt_injects_handoff()
        && handoff_scoped
    {
        let client = build_client();
        let bearer = hook_spool::resolve_bearer(&client, &dd, effective_token).await;
        let native_session_qs = canonical_session_id
            .as_deref()
            .map_or_else(String::new, |session_id| {
                format!("&session_id={}", url_encode(session_id))
            });
        // Gate the `[briefing]` params to the FIRST user prompt of the
        // session: kimi has no working SessionStart injection, so the brief
        // is delivered here exactly once (parity with Claude); afterwards
        // the handoff fetch continues on every prompt — it is cheap and
        // self-limiting (empty body when nothing is pending) — but without
        // `&briefing`/`&briefing_budget`, so the server does not recompose
        // the brief per prompt. The marker survives `/clear`, so re-briefing
        // after a context clear is not supported in v1.
        let briefed_path = policy_cwd
            .as_deref()
            .filter(|cwd| marker_requests_briefing(cwd))
            .map(|_| {
                briefed_marker_path(
                    &dd,
                    &args.agent,
                    canonical_session_id.as_deref(),
                    policy_cwd.as_deref(),
                )
            });
        // The profile digest rides the first prompt the same way, gated on its
        // own marker because it is on by default rather than an opt-in.
        let profile_path = profile_digest_marker_path(briefed_marker_path(
            &dd,
            &args.agent,
            canonical_session_id.as_deref(),
            policy_cwd.as_deref(),
        ));
        let profile_qs = if profile_path.is_file() {
            "&profile_digest=0"
        } else {
            ""
        };
        let handoff_qs = if briefed_path.as_ref().is_some_and(|path| path.is_file()) {
            policy_cwd
                .as_deref()
                .map(|cwd| {
                    marker_query_suffix_without_briefing(
                        cwd,
                        args.project_strategy.and_then(|s| s.baked()),
                    )
                })
                .unwrap_or_default()
        } else {
            qs.clone()
        };
        let handoff_url = format!(
            "{base}/handoff?agent={}{handoff_qs}{managed_qs}{native_session_qs}{profile_qs}{claim_qs}",
            args.agent
        );
        let handoff =
            get_handoff(&client, &handoff_url, bearer.as_deref(), handoff_timeout()).await;
        // Mark the session as briefed only AFTER the GET completed — success
        // OR error. Fail-open on purpose: with the server down, repeating
        // the brief-flagged request on every prompt would not deliver
        // anything anyway, and the one lost brief is recovered on the next
        // session.
        if let Some(path) = briefed_path.as_deref() {
            mark_briefed(path);
        }
        mark_briefed(&profile_path);
        if let Some(handoff) = handoff {
            if agent_kind == AgentKind::Junie {
                writeln!(stdout, "{}", user_prompt_context_envelope(&handoff))?;
            } else {
                writeln!(stdout, "{handoff}")?;
            }
        }
        // Never print the usual `{}` here: kimi injects any non-empty stdout
        // into the turn verbatim, so an envelope would become user-visible
        // text. Empty handoff or any fetch error means print nothing at all
        // (kimi ignores empty stdout; warnings go to stderr).
        return Ok(());
    }

    // user-prompt, Claude Code only: hook-driven workstream attach (#2113)
    // checks whether an idle attached lease was superseded by another session
    // and surfaces a one-time notice instead of stealing the lease or failing.
    if !external_capture
        && managed_qs.is_empty()
        && !subagent_payload
        && hook_event == HookEvent::UserPrompt
        && agent_kind == AgentKind::ClaudeCode
        && ai_memory_hooks::agent_from_payload(&json) != Some(AgentKind::Cursor)
        && let Some(cwd) = policy_cwd.as_deref()
        && let Some(session_id) = canonical_session_id.as_deref()
        && marker_requests_workstream_attach_with_home(cwd, home.as_deref())
    {
        let routing_qs = marker_query_suffix_without_briefing(
            cwd,
            args.project_strategy.and_then(|s| s.baked()),
        );
        let fp_qs = attach_fingerprint_suffix_with_home(cwd, home.as_deref());
        if !fp_qs.is_empty() {
            let client = build_client();
            let bearer = hook_spool::resolve_bearer(&client, &dd, effective_token).await;
            let poll_url = hook_url(
                base,
                &format!(
                    "/hook/attach/poll?agent={}{routing_qs}&session_id={}{fp_qs}",
                    args.agent,
                    url_encode(session_id),
                ),
            );
            if let Some(poll) =
                post_attach_poll(&client, &poll_url, bearer.as_deref(), handoff_timeout()).await
                && poll.state == ai_memory_core::AttachedSessionState::Superseded
                && let (Some(ws_id), Some(ws_name)) =
                    (poll.workstream_id, poll.workstream_name.as_deref())
            {
                let shown = attach_superseded_state_path(&dd, &args.agent, session_id, ws_id);
                if !shown.is_file() {
                    mark_attach_superseded_shown(&shown);
                    let notice = format!(
                        "> **ai-memory: managed workstream `{ws_name}` moved to another session while this session was idle** — continuing as an unattached direct session so the newer session's lease is not disturbed."
                    );
                    writeln!(stdout, "{}", user_prompt_context_envelope(&notice))?;
                    return Ok(());
                }
            }
        }
    }

    // user-prompt, Claude Code only: `[routing] brief_on_project_change`
    // (#2103). A prompt whose marker routes somewhere the session has not
    // asked about asks `GET /brief` for that project's core brief. The server
    // owns the opt-in, the "differs from the session's project" test and the
    // once-per-project record; this side only avoids a request per prompt by
    // asking when the marker routing changed since the last ask, and only for
    // a marker-declared project (`project_src=marker`). The envelope is the one
    // the inbox notice below uses. Cursor runs these hook settings too, so a
    // Cursor payload gets nothing.
    if hook_event == HookEvent::UserPrompt
        && agent_kind == AgentKind::ClaudeCode
        && ai_memory_hooks::agent_from_payload(&json) != Some(AgentKind::Cursor)
        && let Some(cwd) = policy_cwd.as_deref()
        && let Some(session_id) = canonical_session_id.as_deref()
    {
        let routing_qs = marker_query_suffix_without_briefing(
            cwd,
            args.project_strategy.and_then(|s| s.baked()),
        );
        let asked = project_brief_state_path(&dd, &args.agent, Some(session_id), Some(cwd));
        if routing_qs.contains("&project_src=marker")
            && !project_brief_state_matches(&asked, &routing_qs)
        {
            let client = build_client();
            let bearer = hook_spool::resolve_bearer(&client, &dd, effective_token).await;
            let brief_url = format!(
                "{base}/brief?agent={}{routing_qs}&session_id={}&project_change=1",
                args.agent,
                url_encode(session_id),
            );
            let brief =
                get_handoff(&client, &brief_url, bearer.as_deref(), handoff_timeout()).await;
            record_project_brief_state(&asked, &routing_qs);
            if let Some(brief) = brief {
                writeln!(stdout, "{}", user_prompt_context_envelope(&brief))?;
                return Ok(());
            }
        }
    }

    // user-prompt, Claude Code only: a repository that opted into
    // `[messaging] inbox_notice_on_prompt` (#1942) gets the same count-only
    // inbox notice a session start appends, on every prompt, deduplicated on
    // count change. `inbox_only=1` makes the server return only that notice
    // and skip every claim, write and active-project publish; `handoff=0`,
    // `recovery=0`, `profile_digest=0` (each sent once: a repeated key is a
    // 400, see `inbox_notice_query_suffix`) and no `briefing` keep an older server
    // that ignores the flag to the same body (the baton stays unclaimed,
    // unlike the kimi path above, which is Claude's baton-delivery
    // substitute). The response is a count and the inbox's own names, never
    // message text. Cursor runs these hook settings too; its handling of the
    // envelope is unverified, so a Cursor payload gets nothing (same guard
    // as the recap above).
    if hook_event == HookEvent::UserPrompt
        && agent_kind == AgentKind::ClaudeCode
        && ai_memory_hooks::agent_from_payload(&json) != Some(AgentKind::Cursor)
        && let Some(cwd) = policy_cwd.as_deref()
        && marker_requests_inbox_notice(cwd)
    {
        let client = build_client();
        let bearer = hook_spool::resolve_bearer(&client, &dd, effective_token).await;
        let native_session_qs = canonical_session_id
            .as_deref()
            .map_or_else(String::new, |session_id| {
                format!("&session_id={}", url_encode(session_id))
            });
        let notice_url = format!(
            "{base}/handoff?agent={}{qs}{native_session_qs}",
            args.agent,
            qs = inbox_notice_query_suffix(cwd, args.project_strategy.and_then(|s| s.baked())),
        );
        let notice = get_handoff(&client, &notice_url, bearer.as_deref(), handoff_timeout()).await;
        let shown = inbox_notice_state_path(
            &dd,
            &args.agent,
            canonical_session_id.as_deref(),
            policy_cwd.as_deref(),
        );
        match notice.as_deref() {
            // Zero agent-visible mail (or a failed fetch — indistinguishable
            // here, which only ever costs one re-notice after an outage):
            // clear the dedup state so the next rise notifies again, and say
            // nothing.
            None => {
                let _ = fs::remove_file(&shown);
            }
            // Same notice as last time: the count (and the inbox's own
            // names) have not changed, so the prompt stays quiet.
            Some(notice) if inbox_notice_already_shown(&shown, notice) => {}
            Some(notice) => {
                mark_inbox_notice_shown(&shown, notice);
                writeln!(stdout, "{}", user_prompt_context_envelope(notice))?;
                return Ok(());
            }
        }
    }

    // user-prompt: Hermes ignores `on_session_start` stdout, but adds a
    // `pre_llm_call` JSON `context` to the upcoming turn. Check every primary
    // prompt so a resumed native session can receive a handoff produced while
    // another harness was active. Only a genuinely new session asks for the
    // startup briefing/profile digest; later or resumed prompts request an
    // already-open handoff only.
    if hermes_user_prompt && handoff_scoped {
        let client = build_client();
        let bearer = hook_spool::resolve_bearer(&client, &dd, effective_token).await;
        let native_session_qs = canonical_session_id
            .as_deref()
            .map_or_else(String::new, |session_id| {
                format!("&session_id={}", url_encode(session_id))
            });
        let handoff_qs = if hermes_first_prompt {
            qs.clone()
        } else {
            policy_cwd
                .as_deref()
                .map(|cwd| {
                    marker_query_suffix_without_briefing(
                        cwd,
                        args.project_strategy.and_then(|s| s.baked()),
                    )
                })
                .unwrap_or_default()
        };
        let profile_qs = if hermes_first_prompt {
            ""
        } else {
            "&profile_digest=0"
        };
        let handoff_url = format!(
            "{base}/handoff?agent={}{handoff_qs}{managed_qs}{native_session_qs}{profile_qs}{claim_qs}",
            args.agent
        );
        if let Some(handoff) =
            get_handoff(&client, &handoff_url, bearer.as_deref(), handoff_timeout()).await
        {
            writeln!(stdout, "{}", hermes_prompt_context_envelope(handoff))?;
            return Ok(());
        }
    }

    // post-tool-use: Grok shows hookSpecificOutput.additionalContext to the
    // model after the tool result. SessionStart and UserPromptSubmit stdout
    // are discarded, so this is the event that can carry a handoff without
    // burning it. One fetch per session. A session that never calls a tool
    // leaves the handoff open for memory_handoff_accept.
    // The same event carries a "reload context" recap the session's prompt
    // asked for, once, after any handoff.
    if HookEvent::parse(&args.event) == HookEvent::PostToolUse
        && AgentKind::from_wire(&args.agent).post_tool_injects_handoff()
        && !subagent_payload
    {
        let shown = handoff_shown_path(
            &dd,
            &args.agent,
            canonical_session_id.as_deref(),
            policy_cwd.as_deref(),
        );
        let recap_pending = recap_pending_path(
            &dd,
            &args.agent,
            canonical_session_id.as_deref(),
            policy_cwd.as_deref(),
        );
        let wants_handoff = handoff_scoped && !shown.is_file();
        let wants_recap = canonical_session_id.is_some() && recap_pending_is_fresh(&recap_pending);
        if wants_handoff || wants_recap {
            let client = build_client();
            let bearer = hook_spool::resolve_bearer(&client, &dd, effective_token).await;
            let mut parts = Vec::new();
            if wants_handoff {
                let native_session_qs = canonical_session_id
                    .as_deref()
                    .map_or_else(String::new, |session_id| {
                        format!("&session_id={}", url_encode(session_id))
                    });
                let handoff_url = format!(
                    "{base}/handoff?agent={}{qs}{managed_qs}{native_session_qs}{claim_qs}",
                    args.agent
                );
                // Only a real body consumes this session's one chance. An empty
                // or failed claim must retry on the next parent tool; a child
                // session that errors must not burn the baton for the parent.
                if let Some(handoff) =
                    get_handoff(&client, &handoff_url, bearer.as_deref(), handoff_timeout()).await
                {
                    mark_briefed(&shown);
                    parts.push(handoff);
                }
            }
            // With no handoff the server's default budget already fits.
            let recap_budget = match parts.first() {
                Some(handoff) => grok_recap_room(handoff.chars().count()).map(Some),
                None => Some(None),
            };
            if wants_recap
                && let Some(session_id) = canonical_session_id.as_deref()
                && let Some(budget) = recap_budget
            {
                let url = recap_url(base, &args.agent, session_id, budget);
                if let Some(recap) =
                    get_handoff(&client, &url, bearer.as_deref(), handoff_timeout()).await
                {
                    let _ = fs::remove_file(&recap_pending);
                    parts.push(recap);
                }
            }
            if !parts.is_empty() {
                let envelope = grok_post_tool_handoff_envelope(&parts.join("\n\n"));
                writeln!(stdout, "{envelope}")?;
                return Ok(());
            }
        }
    }

    // Hook-driven workstream attach (#2113): incrementally import the Claude
    // transcript tail on `Stop`, and run a final import + lease release on
    // `SessionEnd` before the spooled `session-end` event drains.
    if !external_capture
        && managed_qs.is_empty()
        && ((hook_event == HookEvent::Stop && !subagent_payload)
            || hook_event == HookEvent::SessionEnd)
        && agent_kind == AgentKind::ClaudeCode
        && ai_memory_hooks::agent_from_payload(&json) != Some(AgentKind::Cursor)
        && let Some(cwd) = policy_cwd.as_deref()
        && let Some(session_id) = canonical_session_id.as_deref()
        && marker_requests_workstream_attach_with_home(cwd, home.as_deref())
    {
        let routing_qs = marker_query_suffix_without_briefing(
            cwd,
            args.project_strategy.and_then(|s| s.baked()),
        );
        let fp_qs = attach_fingerprint_suffix_with_home(cwd, home.as_deref());
        sync_attached_claude_transcript(
            &dd,
            base,
            &args.agent,
            &routing_qs,
            &fp_qs,
            session_id,
            cwd,
            home.as_deref(),
            &runtime_env,
            &json,
            &spool_policy.sanitize,
            effective_token,
            hook_event == HookEvent::SessionEnd,
        )
        .await;
    }

    // Drain only after enqueue. A worker that kills children on hook exit
    // needs the delivery attempt to finish before we return.
    if !external_capture
        && let Some(limits) = in_process_drain_limits(agent_kind, hook_event, &runtime_env)
    {
        drain_boundary_in_process(&spool, &dd, install_token, max_attempts, limits).await;
    } else if !external_capture
        && (incremental_background_drain
            || should_spawn_background_drainer(&args.event)
            || json.get("_ai_memory_usage_calls").is_some())
        && let Err(err) = after_background_drain_event_enqueue(
            &dd,
            // The install's own token, resolved the same way an install-default
            // event authenticates: `--auth-token`, else `AI_MEMORY_AUTH_TOKEN`,
            // else the copy `install-hooks --apply` persisted under the data
            // dir (#552, #3521). Current by construction either way. The drain
            // uses it only to retry an install-default entry the server has
            // already rejected with 401 (#542); a profile entry retries with
            // its own profile's token, so a profile's token is never handed
            // over here.
            install_token,
            spawn_background_drainer,
        )
    {
        eprintln!(
            "{}",
            crate::localization::process_diagnostic(&format!(
                "ai-memory hook warning: failed to start background spool drainer; event remains queued: {err}"
            ))
        );
    }

    write_success_response(stdout, agent_kind, hook_event)?;
    Ok(())
}

fn parse_hook_payload(mut payload: String) -> serde_json::Result<(String, serde_json::Value)> {
    if payload.starts_with('\u{feff}') {
        payload.drain(..'\u{feff}'.len_utf8());
    }
    match serde_json::from_str(&payload) {
        Ok(json) => Ok((payload, json)),
        // The repaired text becomes the spooled body: the server parses it
        // with `serde_json` too and would reject the original.
        Err(error) => {
            let repaired =
                ai_memory_hooks::replace_lone_surrogate_escapes(&payload).ok_or(error)?;
            let json = serde_json::from_str(&repaired)?;
            Ok((repaired, json))
        }
    }
}

fn hook_context(agent: &str, raw: &serde_json::Value) -> (Option<String>, Option<String>) {
    let (_, session_id) = canonical_context(raw);
    let cwd = resolve_hook_cwd_with(agent, raw, env_lookup, || std::env::current_dir().ok());
    (cwd, session_id)
}

#[derive(Debug, PartialEq, Eq)]
struct FileRouteAnchor {
    marker: Option<PathBuf>,
    repository: Option<PathBuf>,
}

/// Find the existing directory that can establish routing for a file target.
/// New files may name one or more not-yet-created parent directories.
fn existing_target_dir(path: &Path) -> Option<PathBuf> {
    let mut candidate = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    loop {
        if candidate.is_dir() {
            return Some(candidate);
        }
        candidate = candidate.parent()?.to_path_buf();
    }
}

fn file_route_anchor(cwd: &Path) -> FileRouteAnchor {
    let cwd_text = cwd.to_string_lossy();
    FileRouteAnchor {
        marker: crate::marker::find_marker(&cwd_text),
        repository: ai_memory_consolidate::discover_main_repo_root(cwd).ok(),
    }
}

/// The session's directory for a Codex tool event whose reported cwd is not a
/// project, or `None` to keep the reported cwd.
///
/// Codex 0.166 and later report a tool call's resolved working directory (the
/// command's `workdir`) as the hook input's `cwd`, and keep the hook process
/// itself in the session's directory (openai/codex #57198 and #57203; source:
/// `hooks/src/events/common.rs` `command_input_cwd`, and the dispatcher runs
/// every handler in the turn's cwd). A command run in `/tmp/x` therefore
/// reported `/tmp/x`, which named and created an `x` project and split the
/// session across projects. A workdir under no `.git` and no marker is not a
/// project, so the event routes by the process cwd, where Codex runs the hook.
/// The checkout test is the lexical `.git` walk the script bundles mirror,
/// which costs no repository discovery on the hook path. A workdir inside a
/// checkout, the session's or another one, keeps the reported cwd as before.
/// Older Codex reported the session's directory, which equals the process
/// cwd, so nothing changes there.
fn codex_session_cwd_for_tool(
    reported: &str,
    current_dir: impl FnOnce() -> Option<PathBuf>,
) -> Option<String> {
    let session_dir = current_dir()?;
    if Path::new(reported) == session_dir {
        return None;
    }
    let is_project = existing_target_dir(Path::new(reported)).is_some_and(|dir| {
        crate::marker::checkout_root(&dir).is_some()
            || crate::marker::find_marker(&dir.to_string_lossy()).is_some()
    });
    (!is_project).then(|| session_dir.to_string_lossy().into_owned())
}

/// Pick a destination cwd only when a tool call's absolute location (file
/// targets, a search directory, a shell `workdir`) proves a single
/// repository/marker boundary different from the payload cwd, and the payload
/// cwd's own capture policy would keep the event.
///
/// The second condition keeps a reroute from escaping the source's
/// `ignore_paths`: patterns may name paths outside the source checkout
/// (`~/vault/**`, an absolute path), and a shell command's arguments may name
/// source files while its `workdir` points elsewhere. Without a reroute the
/// event stays with the payload cwd, whose policy then drops it exactly as it
/// would have before any rerouting existed.
pub(crate) fn tool_location_routing_cwd(
    agent: AgentKind,
    raw: &serde_json::Value,
    payload_cwd: &str,
) -> Option<String> {
    let paths = absolute_tool_location_paths(agent, raw, payload_cwd)?;
    let source_dir = existing_target_dir(Path::new(payload_cwd))?;
    let source_anchor = file_route_anchor(&source_dir);
    let mut selected: Option<(FileRouteAnchor, PathBuf)> = None;
    for path in paths {
        let dir = existing_target_dir(Path::new(&path))?;
        let anchor = file_route_anchor(&dir);
        // An arbitrary absolute path is not a project and must not mint a new
        // scope merely because a file tool happened to inspect it.
        if anchor.marker.is_none() && anchor.repository.is_none() {
            return None;
        }
        match &selected {
            Some((expected, _)) if *expected != anchor => return None,
            Some(_) => {}
            None => selected = Some((anchor, dir)),
        }
    }
    let (target_anchor, dir) = selected?;
    if target_anchor == source_anchor {
        return None;
    }
    let source_keeps = capture_policy(payload_cwd)
        .inspect(agent, raw, &lexical_capture_cwd(payload_cwd))
        .protocol()
        .disposition()
        == CaptureDisposition::Keep;
    source_keeps.then(|| dir.to_string_lossy().into_owned())
}

/// The directory a tool call's relative arguments name files in, when the
/// harness reports it as the payload's top-level `cwd` but the event may route
/// by another directory: Cursor (#2546) and Antigravity (#2888) route by their
/// first workspace root while `cwd` is where the command runs, and a Codex
/// tool call made outside any checkout routes by the session's directory
/// while `cwd` is the command's `workdir`. Capture policy judges a call from
/// both directories and keeps the stricter decision, so `cat token.env` run in
/// an ignored subdirectory drops whichever directory the event routes by.
///
/// `None` for a missing or relative `cwd`, and for Hermes, whose `cwd` is its
/// own process directory rather than where its tools run.
fn reported_command_cwd(agent: AgentKind, raw: &serde_json::Value) -> Option<String> {
    if agent == AgentKind::Hermes {
        return None;
    }
    raw.get("cwd")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|cwd| Path::new(cwd).is_absolute())
        .map(str::to_owned)
}

/// How many markers other than the event's own one tool call may make
/// [`foreign_capture_decision`] apply.
const MAX_FOREIGN_MARKERS: usize = 16;
/// How many directories, and directory entries read, following the glob
/// syntax of one tool call's locations may cost, and how long: a hook has
/// about 200 ms in all.
const MAX_GLOB_DIRECTORIES: usize = 256;
const MAX_GLOB_ENTRIES: usize = 32_768;
const MAX_GLOB_TIME: Duration = Duration::from_millis(50);
/// How many filesystem probes looking up the markers of one call's locations
/// may cost; each directory's marker is found once ([`MarkerMemo`]), so only
/// a tree built to be deep and wide reaches it.
///
/// [`MarkerMemo`]: crate::marker::MarkerMemo
const MAX_LOOKUP_PROBES: usize = 16_384;

/// The stricter decision of every other marker that governs a location the
/// tool call names: a file-tool target, or a path a shell argument spells,
/// resolved from the event's `cwd`. A checkout's `ignore_paths` must hold
/// when the call is made from another checkout or an unmarked directory
/// (`cat ../a/secret.env`), so each such marker's policy inspects the call
/// as the event's own does. `None` when no other marker governs one.
///
/// Markers are found by the same lexical walk as the event's (no
/// canonicalization), from the nearest existing directory of each location,
/// with each directory's answer remembered for every lookup that passes it
/// ([`MarkerMemo`]), so a deep tree costs one probe per directory. A location
/// with glob syntax ([`glob_walk`]) is looked up from its literal root first,
/// and, when that root lies outside the event's own checkout, every directory the
/// glob could pass through below the root is checked for a marker of its
/// own: each glob segment lists the child directories (never following a
/// symlink), and a `**` lists the whole subtree except the own checkout's. A
/// glob rooted inside the event's own checkout is not walked, so a monorepo's
/// `packages/*/x` costs nothing; a checkout nested inside the event's own is
/// not reached through one. The own checkout is the nearest `.git` root of
/// the cwd unless that is the filesystem root or lies at or above the home
/// directory ([`own_checkout`]).
///
/// The walk and the lookups share one budget of time, directories, entries
/// and probes. Locations outside the own checkout come first: there a call
/// naming more locations or markers than the bounds, a walk or lookup past
/// the budget, glob syntax the walk cannot follow, or locations that cannot
/// be read is unprovable and gets the fail-closed decision of an invalid
/// policy. Inside the own checkout the own policy governs, so running out of
/// budget there ends the lookup without failing closed.
///
/// [`MarkerMemo`]: crate::marker::MarkerMemo
pub(crate) fn foreign_capture_decision(
    agent: AgentKind,
    raw: &serde_json::Value,
    inspection_cwd: &str,
    own_marker: Option<&Path>,
) -> Option<CaptureDecision> {
    foreign_decision_within(
        agent,
        raw,
        inspection_cwd,
        own_marker,
        home_dir().as_deref(),
        || GlobBudget::new(MAX_GLOB_TIME),
    )
}

/// [`foreign_capture_decision`] with the home directory and the budget given;
/// the budget is made once the event's own lookups are done.
fn foreign_decision_within(
    agent: AgentKind,
    raw: &serde_json::Value,
    inspection_cwd: &str,
    own_marker: Option<&Path>,
    home: Option<&Path>,
    budget: impl FnOnce() -> GlobBudget,
) -> Option<CaptureDecision> {
    let unprovable = || {
        Some(
            CapturePolicy::resolve(CaptureSource::Invalid, inspection_cwd, None).inspect(
                agent,
                raw,
                inspection_cwd,
            ),
        )
    };
    let Some(locations) =
        capture_lookup_locations(agent, raw, inspection_cwd, home.and_then(Path::to_str))
    else {
        return unprovable();
    };
    let mut markers: Vec<PathBuf> = Vec::new();
    let mut memo = crate::marker::MarkerMemo::with_home(home);
    // The event's own lookups already paid for these, outside the budget; a
    // location below the cwd then stops at it.
    let cwd = Path::new(inspection_cwd);
    let checkout = memo
        .checkout_root(cwd, &mut || Some(()))
        .flatten()
        .filter(|root| own_checkout(root, home));
    memo.remember(cwd, own_marker);
    if cwd.is_dir() {
        memo.note_directory(cwd);
    }
    let mut walk = budget();
    // Locations outside the own checkout first: there another checkout's
    // policy may apply, so running out of budget there is unprovable, and a
    // long list inside the checkout must not spend it first. Inside it the
    // own policy governs, as for a glob rooted there; a marker nested in it
    // is found while the budget lasts, the shallowest locations first.
    let (outside, mut inside): (Vec<LookupLocation>, Vec<LookupLocation>) =
        locations.into_iter().partition(|location| {
            checkout
                .as_deref()
                .is_none_or(|checkout| !Path::new(&location.path).starts_with(checkout))
        });
    inside.sort_by_key(|location| Path::new(&location.path).components().count());
    let inside_from = outside.len();
    for (index, location) in outside.into_iter().chain(inside).enumerate() {
        // Past a bound, a location inside the own checkout ends the lookup;
        // one outside it is unprovable.
        let exhausted = || {
            if index >= inside_from {
                None
            } else {
                Some(unprovable())
            }
        };
        let (lookup, steps) = match location.walk() {
            GlobWalk::Literal => (location.path, None),
            GlobWalk::Unprovable => return unprovable(),
            GlobWalk::Walk { root, steps } => (root, Some(steps)),
        };
        // The literal root's marker first: a few probes, before a directory
        // listing that may spend the rest of the time budget on its own.
        let Some(dir) = memo.existing_dir(Path::new(&lookup), &mut || walk.probe()) else {
            match exhausted() {
                Some(decision) => return decision,
                None => break,
            }
        };
        let marker = match dir {
            Some(dir) => {
                let Some(marker) = memo.find_marker(&dir, &mut || walk.probe()) else {
                    match exhausted() {
                        Some(decision) => return decision,
                        None => break,
                    }
                };
                marker
            }
            None => None,
        };
        let below = match steps {
            Some(steps) => {
                let Some(found) =
                    walk.markers_below(Path::new(&lookup), &steps, checkout.as_deref())
                else {
                    return unprovable();
                };
                found
            }
            None => Vec::new(),
        };
        for marker in marker.into_iter().chain(below) {
            if Some(marker.as_path()) == own_marker || markers.contains(&marker) {
                continue;
            }
            if markers.len() == MAX_FOREIGN_MARKERS {
                return unprovable();
            }
            markers.push(marker);
        }
    }
    markers
        .iter()
        .map(|marker| {
            marker_capture_policy(marker, inspection_cwd).inspect(agent, raw, inspection_cwd)
        })
        .reduce(CaptureDecision::stricter)
}

/// Whether a checkout root counts as the event's own for the rules that a
/// glob rooted inside it is not walked and that its locations come last:
/// not the filesystem root, and not at or above the home directory (a
/// dotfiles repository in `$HOME` would otherwise make every other checkout
/// under it "own"). It still counts as a checkout for marker lookups.
fn own_checkout(root: &Path, home: Option<&Path>) -> bool {
    let home = home.map(crate::marker::absolute_normalized);
    root.parent().is_some() && !home.is_some_and(|home| home.starts_with(root))
}

/// What following one call's glob locations and looking up their markers
/// has cost so far.
struct GlobBudget {
    directories: usize,
    entries: usize,
    probes: usize,
    /// Time spent since the walk started; injectable so a test can stand in
    /// for a slow filesystem.
    elapsed: Box<dyn FnMut() -> Duration>,
    limit: Duration,
}

impl GlobBudget {
    fn new(limit: Duration) -> Self {
        let started = std::time::Instant::now();
        Self::with_clock(limit, Box::new(move || started.elapsed()))
    }

    fn with_clock(limit: Duration, elapsed: Box<dyn FnMut() -> Duration>) -> Self {
        Self {
            directories: 0,
            entries: 0,
            probes: 0,
            elapsed,
            limit,
        }
    }

    /// Counts one more filesystem probe of the marker lookup; `None` past
    /// [`MAX_LOOKUP_PROBES`] or the time budget the walk shares.
    fn probe(&mut self) -> Option<()> {
        self.probes += 1;
        (self.probes <= MAX_LOOKUP_PROBES && (self.elapsed)() <= self.limit).then_some(())
    }

    /// Counts one more directory the glob reaches; `None` past the bound.
    fn reach(&mut self) -> Option<()> {
        self.directories += 1;
        (self.directories <= MAX_GLOB_DIRECTORIES).then_some(())
    }

    /// The marker files of every directory `steps` can reach below `root`,
    /// `root` itself excluded (its lookup is the caller's). Nothing when
    /// `root` lies inside the event's own `checkout`, and a `**` lists
    /// nothing inside it. `None` past the bounds.
    /// A step that reaches no directory ends the walk: the glob then matches
    /// nothing there.
    fn markers_below(
        &mut self,
        root: &Path,
        steps: &[GlobStep],
        checkout: Option<&Path>,
    ) -> Option<Vec<PathBuf>> {
        let mut found = Vec::new();
        if checkout.is_some_and(|checkout| root.starts_with(checkout)) {
            return Some(found);
        }
        let mut current = vec![root.to_path_buf()];
        for step in steps {
            let mut next = Vec::new();
            for dir in &current {
                match step {
                    GlobStep::Named(name) => {
                        let child = dir.join(name);
                        if child.is_dir() {
                            next.push(child);
                        }
                    }
                    GlobStep::Matching(segment) => {
                        next.extend(self.child_directories(dir)?.into_iter().filter(|child| {
                            child.file_name().is_some_and(|name| {
                                glob_segment_matches(segment, &name.to_string_lossy())
                            })
                        }))
                    }
                    GlobStep::Any => next.extend(self.child_directories(dir)?),
                    GlobStep::AnyDepth => {
                        if checkout.is_some_and(|checkout| dir.starts_with(checkout)) {
                            continue;
                        }
                        // Counted as listed: a deep tree must not cost a
                        // full listing before the bound applies. The own
                        // checkout's subtree is skipped, as a glob rooted
                        // in it is.
                        let outside = |path: &PathBuf| {
                            checkout.is_none_or(|checkout| !path.starts_with(checkout))
                        };
                        let mut pending: Vec<PathBuf> = self
                            .child_directories(dir)?
                            .into_iter()
                            .filter(outside)
                            .collect();
                        while let Some(below) = pending.pop() {
                            self.reach()?;
                            pending.extend(
                                self.child_directories(&below)?.into_iter().filter(outside),
                            );
                            next.push(below);
                        }
                    }
                }
            }
            for dir in &next {
                if !matches!(step, GlobStep::AnyDepth) {
                    self.reach()?;
                }
                let marker = dir.join(ai_memory_core::repository_identity::MARKER_FILENAME);
                if marker.is_file() {
                    found.push(marker);
                }
            }
            if next.is_empty() {
                break;
            }
            current = next;
        }
        Some(found)
    }

    /// The child directories of `dir`, symlinks left out. An unreadable
    /// directory has none the glob could match either.
    fn child_directories(&mut self, dir: &Path) -> Option<Vec<PathBuf>> {
        if (self.elapsed)() > self.limit {
            return None;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Some(Vec::new());
        };
        let mut children = Vec::new();
        for entry in entries {
            self.entries += 1;
            if self.entries > MAX_GLOB_ENTRIES {
                return None;
            }
            let Ok(entry) = entry else { continue };
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                children.push(entry.path());
            }
        }
        Some(children)
    }
}

/// Resolve the route for one event.
///
/// The payload's cwd decides; when the payload carries none, the hook
/// process's own cwd does (the agent launches hooks in its workspace). An
/// event without a payload cwd must not escape a profile-routed tree to the
/// install default merely because the harness omitted the field.
fn resolve_hook_route(
    data_dir: &Path,
    policy_cwd: Option<&str>,
    process_cwd: impl FnOnce() -> Option<PathBuf>,
) -> HookRoute {
    let home = super::path_util::home_dir();
    let cwd = policy_cwd
        .map(str::to_owned)
        .or_else(|| process_cwd().map(|dir| dir.to_string_lossy().into_owned()));
    cwd.as_deref().map_or(HookRoute::InstallDefault, |cwd| {
        server_profiles::route_for_cwd(data_dir, cwd, home.as_deref())
    })
}

/// Whether the live hook would deliver events from `destination` to the same
/// server as events from `source`, resolving each like [`resolve_hook_route`].
/// A refused selection on either side delivers nowhere, so it never matches.
/// A transcript import posts everything to one endpoint, so an event the hook
/// would send elsewhere must not ride along.
pub(crate) fn delivers_to_same_server(data_dir: &Path, source: &str, destination: &str) -> bool {
    match (
        resolve_hook_route(data_dir, Some(source), || None),
        resolve_hook_route(data_dir, Some(destination), || None),
    ) {
        (HookRoute::InstallDefault, HookRoute::InstallDefault) => true,
        (HookRoute::Profile(source), HookRoute::Profile(destination)) => source == destination,
        _ => false,
    }
}

/// Whether the live hook would file events from `destination` under the same
/// project as events from `source`. Both must send the same routing hints
/// ([`hook_scope`]). When those hints name no project or identity, the server
/// derives one from the cwd itself. Under the default `basename` strategy it
/// names the project after the cwd's own folder, and a cwd below a project
/// anchored at its repository root (one first seen at that root) joins that
/// project: the two agree in the same directory, or when `source` is the
/// root of the repository and marker boundary `destination` lies in. Two
/// subdirectories of one repository are two projects. Under `repo-root` it
/// matches the cwd to the project that owns the enclosing repository: the
/// two then agree inside one repository and marker boundary, or, outside any
/// repository, in the same directory.
/// A transcript import posts every event under one project, so an event the
/// hook would file under another project must not ride along.
pub(crate) fn routes_to_same_project(source: &str, destination: &str) -> bool {
    routes_to_same_project_with(source, destination, |cwd| hook_scope(cwd, None))
}

fn routes_to_same_project_with(
    source: &str,
    destination: &str,
    scope_of: impl Fn(&str) -> HookScope,
) -> bool {
    let scope = scope_of(source);
    if scope != scope_of(destination) {
        return false;
    }
    if scope.names_the_project() {
        return true;
    }
    let (source_dir, destination_dir) = (
        lexical_capture_cwd(source),
        lexical_capture_cwd(destination),
    );
    if source_dir == destination_dir {
        return true;
    }
    let anchor = |cwd: &str| existing_target_dir(Path::new(cwd)).map(|dir| file_route_anchor(&dir));
    let same_repository = || match (anchor(source), anchor(destination)) {
        (Some(source), Some(destination)) => source.repository.is_some() && source == destination,
        _ => false,
    };
    if scope.derives_from_repo_root() {
        return same_repository();
    }
    let source_dir = Path::new(&source_dir);
    Path::new(&destination_dir).starts_with(source_dir)
        && crate::marker::checkout_root(source_dir).as_deref() == Some(source_dir)
        && same_repository()
}

/// Normalize the raw hook `cwd` into the base `policy.inspect` joins a tool
/// event's relative candidate path onto — lexically, via
/// `marker::absolute_normalized`, NOT `fs::canonicalize` (#671).
///
/// `capture_policy(policy_cwd)` resolves `[capture] ignore_paths` against a
/// marker directory that is itself lexically normalized (never symlink- or
/// verbatim-prefix-resolved). Canonicalizing only this side used to resolve
/// a symlinked cwd to its real target while the marker directory stayed at
/// the symlinked path, so a relative candidate (joined onto the
/// canonicalized cwd) and the marker's `ignore_paths` directory_base ended
/// up in two different path namespaces and never matched
/// (`capture_drop_handles_symlinked_cwd` regressed this way). Normalizing
/// both sides with the same lexical function — instead of resolving either
/// against the filesystem — keeps them in one namespace on every platform,
/// including for a candidate file that doesn't exist on disk (canonicalize
/// would `Err` on that and silently fall back to the raw, un-normalized
/// cwd).
pub(crate) fn lexical_capture_cwd(cwd: &str) -> String {
    crate::marker::absolute_normalized(Path::new(cwd))
        .into_os_string()
        .into_string()
        .unwrap_or_else(|_| cwd.to_owned())
}

/// The `_ai_memory_file` field for a kept file-tool PostToolUse (#1843): the
/// one file the call names, relative to the checkout root of `cwd` (the
/// lexical inspection cwd) and `/`-separated, or why the client has none.
/// `None` when the call names no single file. Lexical like the capture
/// policy, so a symlinked cwd is not resolved; relative to the checkout root
/// rather than the marker, so two worktrees produce the same key.
fn file_path_field(
    agent: AgentKind,
    raw: &serde_json::Value,
    cwd: &str,
) -> Option<serde_json::Value> {
    let FileTarget::One(path) = file_target(agent, raw)? else {
        return None;
    };
    let cwd = Path::new(cwd);
    let Some(root) = crate::marker::checkout_root(cwd) else {
        return Some(file_field(Err(FileSkip::NoCheckout)));
    };
    let absolute = crate::marker::absolute_normalized(&cwd.join(path));
    let Ok(relative) = absolute.strip_prefix(&root) else {
        return Some(file_field(Err(FileSkip::OutsideCheckout)));
    };
    let key = relative
        .components()
        .map(|component| component.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()
        .map(|segments| segments.join("/"))
        .filter(|key| ai_memory_core::valid_file_path_key(key));
    Some(file_field(key.as_deref().ok_or(FileSkip::Refused)))
}

/// File under the data dir holding the per-install capture mode (#446).
///
/// Deliberately a standalone file rather than a flag baked into each agent's
/// hook command: the mode then covers every agent and every render path at
/// once, and `install-hooks --apply` cannot regenerate it away. The reporter's
/// binding requirement was that the protection survive an upgrade — here it
/// does so by construction rather than by preservation logic that a new render
/// path could forget.
pub(crate) const CAPTURE_MODE_FILE: &str = "capture-mode";

/// Marker presence is the opt-in signal under allowlist mode. Resolved from
/// the same upward walk the policy uses, so opting in needs no new file.
fn marker_present(cwd: Option<&str>) -> bool {
    cwd.is_some_and(|cwd| crate::marker::find_marker(cwd).is_some())
}

/// An unreadable routing marker emits nothing rather than guess a scope.
fn routing_valid(cwd: Option<&str>) -> bool {
    cwd.is_none_or(|cwd| crate::marker::routing_selection(cwd).is_ok())
}

/// The hook's repository admission gate (#446) for a transcript import from
/// the checkout at `cwd`: this install's persisted capture mode, the marker
/// opt-in, and a readable routing marker. `backfill` and the `ai-memory run`
/// ledger import nothing — prompts included — from a checkout the live hook
/// would emit nothing for.
pub(crate) fn checkout_admits_capture(data_dir: &Path, cwd: &str) -> bool {
    repository_admits_capture(persisted_capture_mode(data_dir), marker_present(Some(cwd)))
        && routing_valid(Some(cwd))
}

/// Read the persisted capture mode. Anything unreadable, absent, or
/// unrecognised means the historical default: this file can only ever tighten
/// capture, never silently loosen it below what the operator already had.
fn persisted_capture_mode(data_dir: &Path) -> CaptureMode {
    match std::fs::read_to_string(data_dir.join(CAPTURE_MODE_FILE)) {
        Ok(text) if text.trim().eq_ignore_ascii_case("allowlist") => CaptureMode::Allowlist,
        _ => CaptureMode::Denylist,
    }
}

/// Whether this install's capture mode admits a checkout at `cwd`: the same
/// gate a live hook applies, for callers that replay events outside a hook
/// (`finalize-session`).
pub(crate) fn admits_capture_at(data_dir: &Path, cwd: &Path) -> bool {
    let marker_present = crate::marker::find_marker(&cwd.to_string_lossy()).is_some();
    repository_admits_capture(persisted_capture_mode(data_dir), marker_present)
}

fn is_tool_event(event: &str) -> bool {
    matches!(
        event.to_ascii_lowercase().replace(['-', '_'], "").as_str(),
        "pretooluse" | "posttooluse" | "tooluse"
    )
}

/// Resolve the data dir for tests that exercise the hook implementation
/// directly: explicit `--data-dir`, then the captured runtime environment, then
/// the platform local-data directory.
#[cfg(test)]
fn resolve_data_dir(data_dir: Option<&Path>) -> PathBuf {
    resolve_data_dir_with(data_dir, &RuntimeEnv::from_process())
}

fn resolve_data_dir_with(data_dir: Option<&Path>, runtime_env: &RuntimeEnv) -> PathBuf {
    let dir = data_dir
        .map(Path::to_path_buf)
        .or_else(|| runtime_env.data_dir().map(Path::to_path_buf))
        .unwrap_or_else(crate::config::default_data_dir);
    // Recover already-installed hooks that baked a safe verbatim data-dir form.
    match dir.to_str() {
        Some(s) if s.starts_with(r"\\?\") => {
            PathBuf::from(strip_windows_verbatim_prefix(s).into_owned())
        }
        _ => dir,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The native hook's state writers create the directories they own
    /// owner-only whatever the process umask, like the spool and the shell
    /// bundle's `ai_memory_private_mkdir`; an existing directory keeps the
    /// operator's mode.
    #[cfg(unix)]
    #[test]
    fn native_hook_state_dirs_are_created_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let tmp = tempfile::tempdir().unwrap();

        let data = tmp.path().join("fresh-data");
        mark_briefed(&data.join("briefed").join("k1"));
        store_session_id(&data, AgentKind::Zcode, "s-1");
        record_project_brief_state(&data.join("project-brief").join("k1"), "q=1");
        mark_inbox_notice_shown(&data.join("inbox-notice").join("k1"), "notice");
        mark_attach_superseded_shown(&data.join("attach-superseded").join("k1"));
        mark_recap_pending(&data.join("recap").join("k1"));
        claim_conversation_start(&data.join("starts").join("k1"));
        for dir in [
            data.clone(),
            data.join("briefed"),
            data.join("hook-state"),
            data.join("project-brief"),
            data.join("inbox-notice"),
            data.join("attach-superseded"),
            data.join("recap"),
            data.join("starts"),
        ] {
            assert_eq!(mode(&dir), 0o700, "{} is not owner-only", dir.display());
        }

        let existing = tmp.path().join("existing-data");
        fs::create_dir(&existing).unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o755)).unwrap();
        mark_briefed(&existing.join("briefed").join("k1"));
        assert_eq!(
            mode(&existing),
            0o755,
            "an existing data dir keeps its mode"
        );
        assert_eq!(mode(&existing.join("briefed")), 0o700);
    }

    #[test]
    fn lineage_env_forwards_only_a_valid_key() {
        let lookup = |value: Option<&'static str>| {
            move |name: &str| {
                (name == LINEAGE_ENV)
                    .then_some(value)
                    .flatten()
                    .map(str::to_owned)
            }
        };
        for (raw, wire) in [
            ("orca:bot-7.chat_42", "&lineage=orca%3Abot-7.chat_42"),
            (" conv-1 ", "&lineage=conv-1"),
        ] {
            let mut diagnostics = Vec::new();
            assert_eq!(
                lineage_query_suffix_with(lookup(Some(raw)), &mut diagnostics),
                wire,
                "{raw:?}"
            );
            assert!(diagnostics.is_empty());
        }
        for unset in [None, Some(""), Some("   ")] {
            let mut diagnostics = Vec::new();
            assert_eq!(
                lineage_query_suffix_with(lookup(unset), &mut diagnostics),
                ""
            );
            assert!(
                diagnostics.is_empty(),
                "an unset or blank lineage is silent"
            );
        }
        let too_long: &'static str = Box::leak("a".repeat(129).into_boxed_str());
        for bad in ["has space", "semi;colon", "slash/x", "ünï", too_long] {
            let mut diagnostics = Vec::new();
            assert_eq!(
                lineage_query_suffix_with(lookup(Some(bad)), &mut diagnostics),
                "",
                "{bad:?}"
            );
            let text = String::from_utf8(diagnostics).unwrap();
            assert_eq!(text.lines().count(), 1, "{bad:?}: {text}");
            assert!(text.contains(LINEAGE_ENV));
            assert!(!text.contains(bad), "the value is not echoed: {text}");
        }
    }

    #[test]
    fn read_capped_stdin_stops_at_the_cap_and_drains_the_rest() {
        for len in [7_usize, 8, 9, 100_000] {
            let mut stdin = std::io::Cursor::new(vec![b'x'; len]);
            assert_eq!(read_capped_stdin(&mut stdin, 8).len(), len.min(8));
            assert_eq!(stdin.position(), len as u64, "the writer must not block");
        }
        // The cut can land inside a character; the payload is then unusable.
        assert_eq!(read_capped_stdin_string("abc\u{e9}".as_bytes(), 4), "");
    }

    #[test]
    fn read_capped_stdin_string_keeps_a_normal_payload_intact() {
        let payload = r#"{"agent":"claude-code","event":"session-end"}"#;
        let read = read_capped_stdin_string(payload.as_bytes(), MAX_HOOK_STDIN_BYTES);
        assert_eq!(read, payload);
    }

    #[test]
    fn auto_handoff_env_forwards_only_an_explicit_opt_out() {
        let lookup = |value: Option<&'static str>| {
            move |name: &str| {
                (name == AUTO_HANDOFF_ENV)
                    .then_some(value)
                    .flatten()
                    .map(str::to_owned)
            }
        };
        for off in ["off", "0", "false", "NO", " Off "] {
            assert_eq!(
                auto_handoff_query_suffix_with(lookup(Some(off))),
                "&auto_handoff=0",
                "{off}"
            );
        }
        for keep in [None, Some(""), Some("on"), Some("1"), Some("maybe")] {
            assert_eq!(auto_handoff_query_suffix_with(lookup(keep)), "", "{keep:?}");
        }
    }

    #[test]
    fn session_origin_env_forwards_only_the_recognised_token() {
        let lookup = |value: Option<&'static str>| {
            move |name: &str| {
                (name == SESSION_ORIGIN_ENV)
                    .then_some(value)
                    .flatten()
                    .map(str::to_owned)
            }
        };
        assert_eq!(
            session_origin_query_suffix_with(lookup(Some("automation"))),
            "&session_origin=automation",
        );
        assert_eq!(
            session_origin_query_suffix_with(lookup(Some(" automation "))),
            "&session_origin=automation",
        );
        // An unknown or absent origin forwards nothing, so the server sees an
        // ordinary interactive session (#2180).
        for none in [
            None,
            Some(""),
            Some("auto"),
            Some("Automation"),
            Some("batch"),
        ] {
            assert_eq!(
                session_origin_query_suffix_with(lookup(none)),
                "",
                "{none:?}"
            );
        }
    }

    /// The regression this whole change exists for. `inspect` runs only for
    /// tool events, so a gate expressed through `CaptureDisposition` would
    /// leave prompt bodies spooling from a repository that never opted in —
    /// reporting it as excluded while writing the text to disk. Pin the fact
    /// that the gate is event-independent.
    #[test]
    fn allowlist_gate_covers_events_that_never_reach_capture_policy() {
        for event in ["user-prompt-submit", "session-start", "session-end", "stop"] {
            assert!(
                !is_tool_event(event),
                "{event} must not be a tool event, or this test proves nothing"
            );
        }
        // With no marker present, allowlist mode admits none of them.
        assert!(!repository_admits_capture(CaptureMode::Allowlist, false));
    }

    /// Close-on-continuation client half: the marker line
    /// is parsed correctly and, critically, removed from what the receiving
    /// agent actually sees — raw protocol metadata must never leak into
    /// injected context.
    #[test]
    fn extract_backfill_marker_parses_and_strips_the_line() {
        use base64::Engine as _;
        let sid = SessionId::new();
        let cwd_b64 = base64::engine::general_purpose::STANDARD.encode("/home/alice/proj");
        let handoff = format!(
            "> some recovery preamble\n\
             {prefix}session_id={sid} agent_kind=codex cwd={cwd_b64} -->\n\
             \u{2015}\u{2015}\u{2015}\n\
             untrusted history here\n",
            prefix = ai_memory_hooks::BACKFILL_MARKER_PREFIX,
        );
        let (candidate, stripped) = extract_backfill_marker(&handoff);
        let candidate = candidate.expect("marker must parse");
        assert_eq!(candidate.session_id, sid.to_string());
        assert_eq!(candidate.agent_kind, AgentKind::Codex);
        assert_eq!(candidate.cwd.as_deref(), Some("/home/alice/proj"));
        assert!(
            !stripped.contains(ai_memory_hooks::BACKFILL_MARKER_PREFIX),
            "the marker line must never reach the receiving agent: {stripped}"
        );
        assert!(stripped.contains("some recovery preamble"));
        assert!(stripped.contains("untrusted history here"));
    }

    #[test]
    fn extract_backfill_marker_absent_returns_text_unchanged() {
        let handoff = "> plain handoff text\nwith no marker at all\n";
        let (candidate, stripped) = extract_backfill_marker(handoff);
        assert!(candidate.is_none());
        assert_eq!(stripped, handoff);
    }

    #[test]
    fn extract_backfill_marker_missing_session_id_or_agent_is_none() {
        let handoff = format!(
            "{prefix}agent_kind=codex cwd= -->\n",
            prefix = ai_memory_hooks::BACKFILL_MARKER_PREFIX
        );
        let (candidate, _) = extract_backfill_marker(&handoff);
        assert!(
            candidate.is_none(),
            "a marker missing the required session_id must not parse"
        );
    }

    #[test]
    fn compute_backfill_usage_unsupported_agent_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(
            compute_backfill_usage(
                AgentKind::Cursor,
                "some-session",
                Some("/proj"),
                &RuntimeEnv::with_process_env_for_tests(&[]),
                Some(tmp.path()),
                tmp.path(),
            )
            .is_none()
        );
    }

    /// Backfill reads each harness home from the captured environment, not
    /// the live process (invariant 1): an injected `CODEX_HOME` finds the old
    /// session's rollout, and without it the home's `.codex` is searched.
    #[test]
    fn compute_backfill_usage_reads_the_captured_codex_home() {
        let tmp = tempfile::tempdir().unwrap();
        let codex_home = tmp.path().join("codex-home");
        let day = codex_home.join("sessions/2026/12/27");
        std::fs::create_dir_all(&day).unwrap();
        let row = serde_json::json!({
            "type": "event_msg", "payload": {"type": "token_count", "info": {
                "total_token_usage": {"input_tokens": 70, "output_tokens": 7}
            }}
        });
        std::fs::write(
            day.join("rollout-2026-12-27T00-00-00-old-session.jsonl"),
            format!("{row}\n"),
        )
        .unwrap();
        let empty_home = tmp.path().join("home");
        let usage = |env: RuntimeEnv| {
            compute_backfill_usage(
                AgentKind::Codex,
                "old-session",
                None,
                &env,
                Some(&empty_home),
                tmp.path(),
            )
            .map(|usage| usage.input_tokens)
        };
        let captured =
            RuntimeEnv::with_process_env_for_tests(&[("CODEX_HOME", codex_home.to_str().unwrap())]);
        assert_eq!(usage(captured), Some(70));
        // Control: without the injected home, the empty home has no rollout.
        let unset = RuntimeEnv::with_process_env_for_tests(&[]);
        assert_eq!(usage(unset), None);
    }

    #[test]
    fn compute_backfill_usage_claude_code_without_cwd_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(
            compute_backfill_usage(
                AgentKind::ClaudeCode,
                "some-session",
                None,
                &RuntimeEnv::with_process_env_for_tests(&[]),
                Some(tmp.path()),
                tmp.path(),
            )
            .is_none()
        );
    }

    /// #2031: Claude Code subagent responses ride only on the main
    /// conversation's events. `drop_subagent_captures` drops a subagent's own
    /// event, and the responses it carried with it.
    #[test]
    fn live_calls_add_subagent_responses_only_to_main_conversation_events() {
        let tmp = tempfile::tempdir().unwrap();
        let transcript = tmp.path().join("session.jsonl");
        let line = |id: &str| {
            let value = serde_json::json!({
                "type": "assistant",
                "message": {"id": id, "usage": {"input_tokens": 1, "output_tokens": 2}}
            });
            format!("{value}\n")
        };
        std::fs::write(&transcript, line("main-1")).unwrap();
        let subagents = tmp.path().join("session").join("subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::write(subagents.join("agent-a1.jsonl"), line("sub-1")).unwrap();
        let data_dir = tmp.path().join("data");
        let path = transcript.to_str().unwrap();
        let calls = |payload: serde_json::Value| {
            compute_live_calls(
                AgentKind::ClaudeCode,
                &payload,
                Some("session"),
                &RuntimeEnv::default(),
                None,
                &data_dir,
                "route",
            )
            .unwrap()
            .calls
            .into_iter()
            .map(|call| call.call_id)
            .collect::<Vec<_>>()
        };

        let subagent_event = serde_json::json!({"transcript_path": path, "agent_id": "a1"});
        assert_eq!(calls(subagent_event), ["main-1"]);
        let main_event = serde_json::json!({"transcript_path": path});
        assert_eq!(calls(main_event), ["main-1", "sub-1"]);
        // `claude --agent` sets `agent_type` on the main session's own events.
        let agent_session = serde_json::json!({"transcript_path": path, "agent_type": "reviewer"});
        assert_eq!(calls(agent_session), ["main-1", "sub-1"]);
    }

    #[test]
    fn persisted_mode_defaults_to_denylist_when_absent() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            persisted_capture_mode(tmp.path()),
            CaptureMode::Denylist,
            "a missing file must not change existing installs"
        );
    }

    #[test]
    fn persisted_mode_reads_allowlist() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(CAPTURE_MODE_FILE), "allowlist\n").unwrap();
        assert_eq!(persisted_capture_mode(tmp.path()), CaptureMode::Allowlist);
    }

    #[test]
    fn unreadable_or_unknown_mode_falls_back_to_denylist_not_allowlist() {
        // Failing "closed" here would be a denial of service: a corrupt file
        // would silently stop all capture. Tightening is the operator's
        // explicit choice, so garbage must read as the historical default.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(CAPTURE_MODE_FILE), "\u{0}not-a-mode").unwrap();
        assert_eq!(persisted_capture_mode(tmp.path()), CaptureMode::Denylist);
    }

    #[test]
    fn admits_capture_at_applies_the_allowlist_to_unmarked_checkouts() {
        let data_dir = tempfile::tempdir().unwrap();
        let checkout = tempfile::tempdir().unwrap();
        assert!(
            admits_capture_at(data_dir.path(), checkout.path()),
            "denylist mode (the default) admits any checkout"
        );
        std::fs::write(data_dir.path().join(CAPTURE_MODE_FILE), "allowlist\n").unwrap();
        assert!(
            !admits_capture_at(data_dir.path(), checkout.path()),
            "allowlist mode admits no checkout without a marker"
        );
        std::fs::write(
            checkout.path().join(".ai-memory.toml"),
            "workspace = \"ws\"\nproject = \"proj\"\n",
        )
        .unwrap();
        assert!(admits_capture_at(data_dir.path(), checkout.path()));
    }

    /// "The server is down": a loopback endpoint that accepts and immediately
    /// closes every connection. A closed port would do, but Windows takes ~2s
    /// to report a refused loopback connect, which made every test that posts
    /// to a dead server cost 2s per request.
    fn dead_server_url() -> String {
        ai_memory_test_support::dead_http_endpoint()
    }

    fn devin_hook_args(event: &str) -> HookArgs {
        HookArgs {
            event: event.into(),
            agent: "devin".into(),
            server_url: dead_server_url(),
            auth_token: None,
            project_strategy: None,
            check_capture: false,
            capture_assistant: false,
            expected_profile: None,
            chain_command_b64: None,
            capture_mode: None,
        }
    }

    fn read_spooled_entries(spool: &Path) -> Vec<hook_spool::SpoolEntry> {
        let mut entries = std::fs::read_dir(spool)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect::<Vec<_>>();
        entries.sort();
        entries
            .into_iter()
            .map(|path| serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap())
            .collect()
    }

    fn query_param<'a>(url: &'a str, key: &str) -> Option<&'a str> {
        url.split('?')
            .nth(1)?
            .split('&')
            .filter_map(|part| part.split_once('='))
            .find_map(|(name, value)| (name == key).then_some(value))
    }

    #[test]
    fn resolve_data_dir_strips_verbatim_prefix_from_baked_arg() {
        // Recover safe verbatim data dirs baked by older installs (#116).
        let resolved =
            resolve_data_dir(Some(Path::new(r"\\?\C:\Users\me\AppData\Local\ai-memory")));
        assert_eq!(
            resolved,
            PathBuf::from(r"C:\Users\me\AppData\Local\ai-memory")
        );
    }

    #[test]
    fn resolve_data_dir_leaves_plain_path_untouched() {
        let resolved = resolve_data_dir(Some(Path::new(r"C:\Users\me\ai-memory")));
        assert_eq!(resolved, PathBuf::from(r"C:\Users\me\ai-memory"));
    }

    #[test]
    fn should_incremental_drain_only_post_tool_use_over_threshold() {
        assert!(should_incremental_drain("post-tool-use", 32, 32));
        assert!(should_incremental_drain("post-tool-use", 100, 32));
        // below threshold: a light session never drains mid-session
        assert!(!should_incremental_drain("post-tool-use", 31, 32));
        // other events only enqueue; boundaries do the real flush
        assert!(!should_incremental_drain("pre-tool-use", 999, 32));
        assert!(!should_incremental_drain("session-start", 999, 32));
        assert!(!should_incremental_drain("session-end", 999, 32));
        assert!(!should_incremental_drain("stop", 999, 32));
    }

    #[test]
    fn boundary_events_trigger_background_drainer() {
        assert!(should_spawn_background_drainer("session-end"));
        assert!(should_spawn_background_drainer("stop"));
        assert!(should_spawn_background_drainer("pre-compact"));

        assert!(!should_spawn_background_drainer("session-start"));
        assert!(!should_spawn_background_drainer("post-tool-use"));
        assert!(!should_spawn_background_drainer("pre-tool-use"));
        assert!(!should_spawn_background_drainer("user-prompt"));
    }

    #[test]
    fn only_zero_session_end_drains_in_process_by_default() {
        for vars in [
            &[][..],
            &[(EPHEMERAL_DRAIN_ENV, "0")],
            &[(EPHEMERAL_DRAIN_ENV, "invalid")],
        ] {
            let env = RuntimeEnv::with_process_env_for_tests(vars);
            for agent in [
                AgentKind::Zero,
                AgentKind::ClaudeCode,
                AgentKind::Codex,
                AgentKind::Zcode,
            ] {
                for event in [
                    HookEvent::SessionStart,
                    HookEvent::PostToolUse,
                    HookEvent::SubagentStop,
                    HookEvent::Stop,
                    HookEvent::SessionEnd,
                ] {
                    assert_eq!(
                        in_process_drain_limits(agent, event, &env).is_some(),
                        agent == AgentKind::Zero && event == HookEvent::SessionEnd,
                        "{agent:?} {event:?}"
                    );
                }
            }
        }
    }

    /// Each documented Antigravity start event, under both the current
    /// rendering (SessionStart → `session-start`, PreInvocation →
    /// `pre-invocation`) and the one earlier installs carry (PreInvocation →
    /// `session-start`).
    #[test]
    fn antigravity_start_events_map_to_conversation_and_turn_boundaries() {
        use AntigravityBoundary::{ConversationStart, LaterInvocation, TurnStart};
        let agy = AgentKind::AntigravityCli;
        for event in ["session-start", ANTIGRAVITY_PRE_INVOCATION_EVENT] {
            for (raw, expected) in [
                (
                    serde_json::json!({"invocationNum": 0, "initialNumSteps": 4}),
                    TurnStart,
                ),
                (serde_json::json!({"invocationNum": 1}), LaterInvocation),
                (serde_json::json!({"invocationNum": 0.5}), LaterInvocation),
                (serde_json::json!({"invocationNum": "0"}), LaterInvocation),
                (serde_json::json!({"invocationNum": null}), LaterInvocation),
                (serde_json::json!({"invocationNum": -1}), LaterInvocation),
            ] {
                assert_eq!(
                    antigravity_boundary(agy, event, &raw),
                    expected,
                    "{event} {raw}"
                );
                assert_eq!(
                    should_process_hook_event(agy, event, &raw),
                    expected != LaterInvocation,
                    "{event} {raw}"
                );
            }
        }
        // Only SessionStart omits the counter; a PreInvocation without it
        // fails closed.
        let session_start = serde_json::json!({"conversationId": "c", "workspacePaths": ["/w"]});
        assert_eq!(
            antigravity_boundary(agy, "session-start", &session_start),
            ConversationStart
        );
        assert_eq!(
            antigravity_boundary(agy, ANTIGRAVITY_PRE_INVOCATION_EVENT, &session_start),
            LaterInvocation
        );
        for (agent, event) in [
            (agy, "post-tool-use"),
            (agy, "pre-tool-use"),
            (agy, "stop"),
            (AgentKind::ClaudeCode, "session-start"),
            (AgentKind::ClaudeCode, ANTIGRAVITY_PRE_INVOCATION_EVENT),
        ] {
            let later = serde_json::json!({"invocationNum": 3});
            assert_eq!(
                antigravity_boundary(agent, event, &later),
                AntigravityBoundary::None,
                "{agent:?} {event}"
            );
            assert!(should_process_hook_event(agent, event, &later));
        }
    }

    #[test]
    fn hook_success_response_is_specific_to_antigravity_pre_tool_use() {
        for (agent, event, expected) in [
            (
                AgentKind::AntigravityCli,
                HookEvent::PreToolUse,
                b"{\"decision\": \"allow\"}\n".as_slice(),
            ),
            (
                AgentKind::AntigravityCli,
                HookEvent::PostToolUse,
                b"{}\n".as_slice(),
            ),
            (
                AgentKind::ClaudeCode,
                HookEvent::PreToolUse,
                b"{}\n".as_slice(),
            ),
            (AgentKind::KiroCli, HookEvent::PreToolUse, b"".as_slice()),
            (AgentKind::KiroCli, HookEvent::SessionStart, b"".as_slice()),
            (AgentKind::KiroCli, HookEvent::UserPrompt, b"".as_slice()),
            (AgentKind::KiroCli, HookEvent::PostToolUse, b"".as_slice()),
            (AgentKind::KiroCli, HookEvent::Stop, b"".as_slice()),
            // CodeBuddy appends exit-0 SessionStart / UserPromptSubmit stdout
            // to the session; other events keep the usual empty object.
            (
                AgentKind::CodeBuddy,
                HookEvent::SessionStart,
                b"".as_slice(),
            ),
            (AgentKind::CodeBuddy, HookEvent::UserPrompt, b"".as_slice()),
            (
                AgentKind::CodeBuddy,
                HookEvent::PostToolUse,
                b"{}\n".as_slice(),
            ),
            (
                AgentKind::WorkBuddy,
                HookEvent::SessionStart,
                b"".as_slice(),
            ),
            (AgentKind::WorkBuddy, HookEvent::UserPrompt, b"".as_slice()),
            (
                AgentKind::WorkBuddy,
                HookEvent::PostToolUse,
                b"{}\n".as_slice(),
            ),
            (AgentKind::IbmBob, HookEvent::SessionStart, b"".as_slice()),
            (AgentKind::IbmBob, HookEvent::UserPrompt, b"".as_slice()),
            (
                AgentKind::IbmBob,
                HookEvent::PostToolUse,
                b"{}\n".as_slice(),
            ),
            (AgentKind::QwenCode, HookEvent::SessionStart, b"".as_slice()),
            (AgentKind::QwenCode, HookEvent::UserPrompt, b"".as_slice()),
            (
                AgentKind::QwenCode,
                HookEvent::PostToolUse,
                b"{}\n".as_slice(),
            ),
            (AgentKind::Qoder, HookEvent::SessionStart, b"".as_slice()),
            (AgentKind::Qoder, HookEvent::UserPrompt, b"".as_slice()),
            (AgentKind::Qoder, HookEvent::PostToolUse, b"{}\n".as_slice()),
            (
                AgentKind::MinimaxCode,
                HookEvent::SessionStart,
                b"".as_slice(),
            ),
            (
                AgentKind::MinimaxCode,
                HookEvent::UserPrompt,
                b"".as_slice(),
            ),
            (
                AgentKind::MinimaxCode,
                HookEvent::PostToolUse,
                b"{}\n".as_slice(),
            ),
        ] {
            let mut output = Vec::new();
            write_success_response(&mut output, agent, event).unwrap();
            assert_eq!(output, expected, "{agent:?} {event:?}");
        }
    }

    fn drain_report(outcome: &hook_spool::LockedDrainResult) -> String {
        let mut out = Vec::new();
        write_drain_report(&mut out, outcome).unwrap();
        String::from_utf8(out).unwrap()
    }

    /// A pass with nothing left behind says nothing, so `hook-drain.log` keeps
    /// receiving only warnings and a healthy instance never grows it.
    #[test]
    fn drain_report_is_silent_on_a_clean_pass() {
        for result in [
            hook_spool::DrainResult::default(),
            hook_spool::DrainResult {
                sent: 12,
                durable: 12,
                remaining: 0,
                dropped: 0,
            },
        ] {
            let report = drain_report(&hook_spool::LockedDrainResult::Drained(result));
            assert!(report.is_empty(), "clean pass emitted: {report}");
        }
    }

    /// The regression #493 exists for. Three passes that mean opposite things —
    /// everything delivered, everything discarded undelivered, and nothing even
    /// attempted because another drainer held the lock — used to produce the
    /// same empty output and the same exit 0, which is what left the reporter
    /// unable to tell a working drain from a silently lossy one. Pin that each
    /// one is now distinguishable from the other two.
    #[test]
    fn drain_report_separates_loss_and_contention_from_a_clean_pass() {
        let clean = drain_report(&hook_spool::LockedDrainResult::Drained(
            hook_spool::DrainResult {
                sent: 5,
                durable: 5,
                remaining: 0,
                dropped: 0,
            },
        ));
        let lossy = drain_report(&hook_spool::LockedDrainResult::Drained(
            hook_spool::DrainResult {
                sent: 0,
                durable: 0,
                remaining: 0,
                dropped: 7,
            },
        ));
        let busy = drain_report(&hook_spool::LockedDrainResult::LockBusy);

        assert!(clean.is_empty());
        assert!(
            lossy.contains("DROPPED") && lossy.contains('7'),
            "a pass that discarded 7 undelivered events must name the loss: {lossy}"
        );
        assert!(
            !busy.contains("queued"),
            "LockBusy is returned before the spool is listed, so the report must \
             not claim anything about queued events: {busy}"
        );
        assert!(
            busy.contains("lock"),
            "a contended pass must say it delivered nothing: {busy}"
        );
        assert_ne!(lossy, busy);
        assert_ne!(lossy, clean);
        assert_ne!(busy, clean);
    }

    /// Events merely still queued (server down, or the budget ran out) are a
    /// warning too — they are the state that precedes the drop — but they must
    /// not be reported as lost.
    #[test]
    fn drain_report_distinguishes_still_queued_from_dropped() {
        let report = drain_report(&hook_spool::LockedDrainResult::Drained(
            hook_spool::DrainResult {
                sent: 1,
                durable: 1,
                remaining: 4,
                dropped: 0,
            },
        ));
        assert!(report.contains("4 still queued"), "{report}");
        assert!(report.contains("0 DROPPED"), "{report}");
    }

    #[test]
    fn kiro_v3_live_lifecycle_fixtures_share_native_context() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/kiro-v3-hook-payloads.json"
        ))
        .unwrap();
        let events = fixture["events"].as_array().unwrap();
        assert_eq!(events.len(), 5);
        for event in events {
            let payload = &event["payload"];
            let (cwd, session_id) = hook_context("kiro-cli", payload);
            assert_eq!(cwd.as_deref(), Some("/workspace/project"));
            assert_eq!(session_id.as_deref(), Some("kiro-v3-session"));
        }
        assert_eq!(events[0]["payload"]["hook_event_name"], "SessionStart");
        assert_eq!(events[1]["payload"]["hook_event_name"], "UserPromptSubmit");
        assert_eq!(events[2]["payload"]["hook_event_name"], "PreToolUse");
        assert_eq!(events[3]["payload"]["hook_event_name"], "PostToolUse");
        assert_eq!(events[4]["payload"]["hook_event_name"], "Stop");
        assert_eq!(events[2]["payload"]["tool_name"], "read_file");
        assert_eq!(
            events[2]["payload"]["tool_input"]["path"],
            "/workspace/project/sample.txt"
        );
    }

    #[test]
    fn cursor_copy_via_claude_code_hooks_is_dropped_only_when_cursor_hooks_exist() {
        let cursor = serde_json::json!({
            "cursor_version": "2026.09.02-c22c1a3",
            "conversation_id": "c1",
        });
        let claude = serde_json::json!({"session_id": "s1"});
        assert!(is_redundant_cursor_copy(
            AgentKind::ClaudeCode,
            &cursor,
            || true
        ));
        // Without Cursor's own hooks the Claude Code path is the only capture.
        assert!(!is_redundant_cursor_copy(
            AgentKind::ClaudeCode,
            &cursor,
            || false
        ));
        // The native Cursor hook itself is never dropped.
        assert!(!is_redundant_cursor_copy(
            AgentKind::Cursor,
            &cursor,
            || true
        ));
        // A real Claude Code payload never consults the filesystem.
        assert!(!is_redundant_cursor_copy(
            AgentKind::ClaudeCode,
            &claude,
            || { panic!("must not check Cursor hooks for a Claude Code payload") }
        ));
    }

    #[tokio::test]
    async fn antigravity_native_pre_tool_use_allows_and_spools_valid_input() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            antigravity_hook_args("pre-tool-use", &dead_server_url()),
            serde_json::json!({
                "conversationId": "agy-session",
                "workspacePaths": [tmp.path()],
                "toolCall": {"name": "view_file", "args": {"AbsolutePath": "README.md"}}
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{\"decision\": \"allow\"}\n");
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)), 1);
    }

    #[tokio::test]
    async fn antigravity_native_pre_tool_use_fails_open_on_malformed_input() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            antigravity_hook_args("pre-tool-use", &dead_server_url()),
            "not-json".into(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{\"decision\": \"allow\"}\n");
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)), 0);
    }

    #[test]
    fn incremental_threshold_parses_and_falls_back() {
        assert_eq!(incremental_drain_threshold_from(|_| Some("64".into())), 64);
        assert_eq!(
            incremental_drain_threshold_from(|_| None),
            DEFAULT_INCREMENTAL_THRESHOLD
        );
        // zero / non-numeric fall back to the default (a 0 threshold would drain
        // on every post-tool-use)
        assert_eq!(
            incremental_drain_threshold_from(|_| Some("0".into())),
            DEFAULT_INCREMENTAL_THRESHOLD
        );
        assert_eq!(
            incremental_drain_threshold_from(|_| Some("abc".into())),
            DEFAULT_INCREMENTAL_THRESHOLD
        );
    }

    #[test]
    fn parse_minutes_falls_back_on_invalid() {
        assert_eq!(
            parse_minutes(None, DEFAULT_DRAIN_TIMEOUT),
            DEFAULT_DRAIN_TIMEOUT
        );
        assert_eq!(
            parse_minutes(Some(String::new()), DEFAULT_DRAIN_TIMEOUT),
            DEFAULT_DRAIN_TIMEOUT
        );
        assert_eq!(
            parse_minutes(Some("abc".into()), DEFAULT_DRAIN_TIMEOUT),
            DEFAULT_DRAIN_TIMEOUT
        );
        // Zero is rejected (a 0-minute timeout would drop every request).
        assert_eq!(
            parse_minutes(Some("0".into()), DEFAULT_DRAIN_TIMEOUT),
            DEFAULT_DRAIN_TIMEOUT
        );
    }

    #[test]
    fn parse_minutes_honours_valid_override() {
        assert_eq!(
            parse_minutes(Some("2".into()), DEFAULT_DRAIN_TIMEOUT),
            Duration::from_secs(120)
        );
        assert_eq!(
            parse_minutes(Some("  3 ".into()), DEFAULT_DRAIN_TIMEOUT),
            Duration::from_secs(180)
        );
    }

    #[test]
    fn parse_minutes_clamps_large_values() {
        assert_eq!(
            parse_minutes(Some("999".into()), DEFAULT_DRAIN_TIMEOUT),
            Duration::from_secs(MAX_OVERRIDE_MINUTES * 60)
        );
    }

    #[test]
    fn background_drain_budget_defaults_and_clamps() {
        assert_eq!(
            background_drain_budget_from(|_| None),
            DEFAULT_BACKGROUND_DRAIN_BUDGET
        );
        assert_eq!(
            background_drain_budget_from(|_| Some("1".into())),
            Duration::from_secs(60)
        );
        assert_eq!(
            background_drain_budget_from(|_| Some("999".into())),
            Duration::from_secs(60 * 60)
        );
    }

    #[test]
    fn devin_query_session_id_is_stable_across_payloads_without_native_id() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let session_start = serde_json::json!({
            "hook_event_name": "SessionStart",
            "source": "startup"
        });
        let post_tool_use = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "exec",
            "tool_input": {"command": "ls"},
            "tool_use_id": "call_c101a272288d400b831e1498",
            "tool_response": {"success": true, "output": "ok", "error": null}
        });

        let first = query_session_id(data_dir, "devin", "session-start", &session_start, None);
        let second = query_session_id(data_dir, "devin", "post-tool-use", &post_tool_use, None);

        assert!(first.is_some());
        assert_eq!(second, first);
        assert_eq!(
            stored_session_id(data_dir, AgentKind::Devin).as_deref(),
            first.as_deref()
        );
    }

    #[tokio::test]
    async fn devin_session_start_real_fixture_without_session_id_or_cwd_is_accepted() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let spool = hook_spool::spool_dir(&data_dir);
        let mut stdout = Vec::new();
        let payload = serde_json::json!({
            "hook_event_name": "SessionStart",
            "source": "startup"
        });

        run_with_payload(
            Some(data_dir),
            devin_hook_args("session-start"),
            payload.to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        let entries = read_spooled_entries(&spool);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].url.contains("event=session-start"));
        assert!(entries[0].url.contains("agent=devin"));
        assert!(
            query_param(&entries[0].url, "session_id").is_some(),
            "{}",
            entries[0].url
        );
        assert!(
            query_param(&entries[0].url, "cwd").is_some(),
            "{}",
            entries[0].url
        );
    }

    /// `GET /handoff` claims a baton in whatever project the server resolves,
    /// so an event that names no directory must not send one: the server
    /// would fall back to its default or the caller's last active project and
    /// consume another repository's handoff. Control: the same event with a
    /// `cwd` claims, scoped to that directory.
    #[tokio::test]
    async fn a_handoff_is_never_claimed_without_a_project_directory() {
        let cases = [
            ("codebuddy", "session-start", serde_json::json!({})),
            ("workbuddy", "session-start", serde_json::json!({})),
            ("ibm-bob", "session-start", serde_json::json!({})),
            ("qwen-code", "session-start", serde_json::json!({})),
            ("mcode", "session-start", serde_json::json!({})),
            (
                "junie",
                "user-prompt-submit",
                serde_json::json!({"prompt": "continue"}),
            ),
            ("claude-code", "session-start", serde_json::json!({})),
            ("codex", "session-start", serde_json::json!({})),
            (
                "kimi-code",
                "user-prompt-submit",
                serde_json::json!({"prompt": "continue"}),
            ),
            (
                "grok",
                "post-tool-use",
                serde_json::json!({"tool_name": "read_file", "tool_input": {}}),
            ),
        ];
        for (agent, event, extra) in cases {
            for with_cwd in [false, true] {
                let tmp = tempfile::tempdir().unwrap();
                let project = tmp.path().join("project");
                std::fs::create_dir(&project).unwrap();
                let (base, mut requests) = serve_requests("200 OK", "OTHER-PROJECT-HANDOFF").await;
                let mut payload = extra.clone();
                payload["session_id"] = "11111111-2222-3333-4444-555555555555".into();
                if with_cwd {
                    payload["cwd"] = project.to_string_lossy().into_owned().into();
                }
                let mut stdout = Vec::new();
                run_with_payload(
                    Some(tmp.path().join("data")),
                    HookArgs {
                        agent: agent.into(),
                        server_url: base,
                        ..devin_hook_args(event)
                    },
                    payload.to_string(),
                    &mut stdout,
                    |_, _| Ok(()),
                )
                .await
                .unwrap();
                let mut recorded = Vec::new();
                while let Some(request) = first_request(&mut requests).await {
                    recorded.push(request);
                }
                let claims: Vec<_> = recorded
                    .iter()
                    .filter(|request| request.starts_with("GET /handoff?"))
                    .collect();
                let stdout = String::from_utf8(stdout).unwrap();
                if with_cwd {
                    assert_eq!(claims.len(), 1, "{agent}: {recorded:?}");
                    let target = claims[0].split_whitespace().nth(1).unwrap();
                    assert_eq!(
                        query_param(target, "cwd"),
                        Some(url_encode(&project.to_string_lossy()).as_str()),
                        "{agent}: the claim names its directory: {target}"
                    );
                    assert!(
                        stdout.contains("OTHER-PROJECT-HANDOFF"),
                        "{agent}: {stdout}"
                    );
                    if agent == "ibm-bob" {
                        assert_eq!(
                            stdout, "OTHER-PROJECT-HANDOFF\n",
                            "Bob consumes plain SessionStart context, not a JSON envelope"
                        );
                    }
                } else {
                    assert!(claims.is_empty(), "{agent}: unscoped claim: {recorded:?}");
                    assert!(
                        !stdout.contains("OTHER-PROJECT-HANDOFF"),
                        "{agent}: {stdout}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn devin_generated_session_id_reaches_startup_handoff_claim() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let (base, mut requests) = serve_requests("200 OK", "DEVIN-HANDOFF").await;
        let mut args = devin_hook_args("session-start");
        args.server_url = base;
        let mut stdout = Vec::new();

        run_with_payload(
            Some(data_dir.clone()),
            args,
            serde_json::json!({
                "hook_event_name": "SessionStart",
                "source": "startup"
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        let mut recorded = Vec::new();
        while let Some(request) = first_request(&mut requests).await {
            recorded.push(request);
        }
        assert!(
            recorded
                .iter()
                .any(|request| request.starts_with("POST /hook")),
            "session start must be posted: {recorded:?}"
        );
        let get = recorded
            .iter()
            .find(|request| request.starts_with("GET /handoff?"))
            .expect("startup handoff must be fetched");
        let request_param = |request: &str| {
            request
                .split_whitespace()
                .nth(1)
                .and_then(|target| query_param(target, "session_id"))
                .map(str::to_owned)
        };
        assert_eq!(
            request_param(get).as_deref(),
            stored_session_id(&data_dir, AgentKind::Devin).as_deref(),
            "the destructive startup claim must use the generated receiver id: {recorded:?}"
        );
    }

    #[tokio::test]
    async fn devin_post_tool_use_real_fixture_without_session_id_or_cwd_is_accepted() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let spool = hook_spool::spool_dir(&data_dir);
        let mut stdout = Vec::new();
        let payload = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "exec",
            "tool_input": {"command": "ls"},
            "tool_use_id": "call_c101a272288d400b831e1498",
            "tool_response": {"success": true, "output": "ok", "error": null}
        });

        run_with_payload(
            Some(data_dir),
            devin_hook_args("post-tool-use"),
            payload.to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        let entries = read_spooled_entries(&spool);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].url.contains("event=post-tool-use"));
        assert!(entries[0].url.contains("agent=devin"));
        assert!(
            query_param(&entries[0].url, "session_id").is_some(),
            "{}",
            entries[0].url
        );
        assert!(
            query_param(&entries[0].url, "cwd").is_some(),
            "{}",
            entries[0].url
        );
    }

    #[tokio::test]
    async fn devin_events_share_session_id_when_payload_omits_it() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let spool = hook_spool::spool_dir(&data_dir);
        let mut stdout = Vec::new();

        run_with_payload(
            Some(data_dir.clone()),
            devin_hook_args("session-start"),
            serde_json::json!({
                "hook_event_name": "SessionStart",
                "source": "startup"
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        run_with_payload(
            Some(data_dir),
            devin_hook_args("post-tool-use"),
            serde_json::json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "exec",
                "tool_input": {"command": "ls"},
                "tool_use_id": "call_c101a272288d400b831e1498",
                "tool_response": {"success": true, "output": "ok", "error": null}
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        let entries = read_spooled_entries(&spool);
        assert_eq!(entries.len(), 2);
        let first = query_param(&entries[0].url, "session_id").unwrap();
        let second = query_param(&entries[1].url, "session_id").unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn devin_query_session_id_does_not_override_native_payload_id() {
        let tmp = tempfile::tempdir().unwrap();
        let with_session = serde_json::json!({
            "session_id": "native-session",
            "hook_event_name": "PostToolUse"
        });

        let id = query_session_id(tmp.path(), "devin", "post-tool-use", &with_session, None);

        assert!(id.is_none());
        assert!(stored_session_id(tmp.path(), AgentKind::Devin).is_none());
    }

    #[tokio::test]
    async fn junie_session_end_reads_usage_from_the_session_it_closes() {
        for (native, pin, expected) in [
            (None, "", 420),
            (None, "pinned", 760),
            (Some("stored"), "pinned", 420),
            (None, "missing", 0),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let data_dir = tmp.path().join("data");
            store_session_id(&data_dir, AgentKind::Junie, "stored");
            for (id, tokens) in [("stored", 420), ("pinned", 760)] {
                let dir = tmp.path().join("sessions").join(id);
                fs::create_dir_all(&dir).unwrap();
                let event = serde_json::json!({
                    "kind": "SessionCostTrajectorySnapshotEvent",
                    "snapshot": {"totals": {"inputTokens": tokens}}
                });
                fs::write(dir.join("events.jsonl"), event.to_string()).unwrap();
            }
            let mut args = devin_hook_args("session-end");
            args.agent = "junie".into();
            let mut payload = serde_json::json!({"project_path": tmp.path()});
            if let Some(id) = native {
                payload["session_id"] = id.into();
            }
            run_with_payload_in_home(
                Some(data_dir.clone()),
                args,
                payload.to_string(),
                &mut Vec::new(),
                |_, _| Ok(()),
                None,
                RuntimeEnv::with_process_env_for_tests(&[
                    ("JUNIE_HOME", tmp.path().to_str().unwrap()),
                    ("AI_MEMORY_SESSION_ID", pin),
                ]),
            )
            .await
            .unwrap();
            let entries = read_spooled_entries(&hook_spool::spool_dir(&data_dir));
            let end = entries
                .iter()
                .find(|e| e.url.contains("event=session-end"))
                .unwrap();
            let body: serde_json::Value = serde_json::from_str(&end.body).unwrap();
            if native.is_none() {
                let id = if pin.is_empty() { "stored" } else { pin };
                assert!(end.url.contains(&format!("&session_id={id}")));
            }
            if expected == 0 {
                assert!(body.get("_ai_memory_usage").is_none());
            } else {
                assert_eq!(body["_ai_memory_usage"]["input_tokens"], expected);
            }
        }
    }

    #[tokio::test]
    async fn native_hook_honours_session_id_env_without_replacing_native_ids_or_fallback_state() {
        for agent in [AgentKind::Devin, AgentKind::Zcode] {
            let tmp = tempfile::tempdir().unwrap();
            let data_dir = tmp.path().join("data");
            store_session_id(&data_dir, agent, "existing-fallback-session");
            let payload = serde_json::json!({
                "cwd": tmp.path(),
                "hook_event_name": "PostToolUse",
                "tool_name": "exec",
                "tool_input": {"command": "printf fixture"},
                "tool_response": {"success": true, "output": "fixture"}
            });

            for (pin, native, expected) in [
                ("launch/a 1", None, Some("launch%2Fa%201")),
                ("launch-b", None, Some("launch-b")),
                ("launch-c", Some("native-session"), None),
                ("", None, Some("existing-fallback-session")),
                ("   ", None, Some("existing-fallback-session")),
            ] {
                let mut payload = payload.clone();
                if let Some(native) = native {
                    payload["session_id"] = native.into();
                }
                let mut args = devin_hook_args("post-tool-use");
                args.agent = agent.as_str().into();
                let mut stdout = Vec::new();
                run_with_payload_in_home(
                    Some(data_dir.clone()),
                    args,
                    payload.to_string(),
                    &mut stdout,
                    |_, _| panic!("a single tool event must not start a drainer"),
                    None,
                    RuntimeEnv::with_process_env_for_tests(&[("AI_MEMORY_SESSION_ID", pin)]),
                )
                .await
                .unwrap();

                let entries = read_spooled_entries(&hook_spool::spool_dir(&data_dir));
                let entry = entries.last().unwrap();
                assert_eq!(
                    query_param(&entry.url, "session_id"),
                    expected,
                    "{agent:?}: {pin:?}"
                );
                let body: serde_json::Value = serde_json::from_str(&entry.body).unwrap();
                assert_eq!(body.get("session_id").and_then(|id| id.as_str()), native);
                assert_eq!(stdout, b"{}\n");
                assert_eq!(
                    stored_session_id(&data_dir, agent).as_deref(),
                    Some("existing-fallback-session"),
                    "an execution's pin must not replace another session's fallback slot"
                );
                // Unit-test spools hold at most three entries. Each case has
                // already inspected its event; keep room for the next one.
                for file in std::fs::read_dir(hook_spool::spool_dir(&data_dir)).unwrap() {
                    let path = file.unwrap().path();
                    if path
                        .extension()
                        .is_some_and(|extension| extension == "json")
                    {
                        std::fs::remove_file(path).unwrap();
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn pinned_devin_session_end_keeps_the_unrelated_fallback_slot() {
        for external_capture in [false, true] {
            for (pin, native, expected) in [
                ("pinned-run", None, Some("existing-fallback-session")),
                ("", None, None),
                ("pinned-run", Some("native-session"), None),
            ] {
                let tmp = tempfile::tempdir().unwrap();
                let data_dir = tmp.path().join("data");
                store_session_id(&data_dir, AgentKind::Devin, "existing-fallback-session");
                let mut payload = serde_json::json!({"cwd": tmp.path()});
                if let Some(native) = native {
                    payload["session_id"] = native.into();
                }
                let mut env = vec![("AI_MEMORY_SESSION_ID", pin)];
                if external_capture {
                    env.push(("AI_MEMORY_CAPTURE_OWNER", "external-fixture"));
                }
                let mut stdout = Vec::new();
                run_with_payload_in_home(
                    Some(data_dir.clone()),
                    devin_hook_args("session-end"),
                    payload.to_string(),
                    &mut stdout,
                    |_, _| Ok(()),
                    None,
                    RuntimeEnv::with_process_env_for_tests(&env),
                )
                .await
                .unwrap();
                assert_eq!(
                    stored_session_id(&data_dir, AgentKind::Devin).as_deref(),
                    expected,
                    "external={external_capture}, pin={pin:?}, native={native:?}"
                );
                assert_eq!(stdout, b"{}\n");
            }
        }
    }

    #[test]
    fn query_session_id_is_opt_in_per_agent() {
        let tmp = tempfile::tempdir().unwrap();
        let raw = serde_json::json!({"hook_event_name": "PostToolUse"});

        let id = query_session_id(tmp.path(), "claude-code", "post-tool-use", &raw, None);

        assert!(id.is_none());
        assert!(stored_session_id(tmp.path(), AgentKind::ClaudeCode).is_none());
    }

    #[test]
    fn zcode_query_session_id_is_stable_across_turns_without_native_id() {
        // ZCode fires Stop at the end of every turn and has no SessionEnd; the
        // stored id must survive Stop so one agent session maps to one
        // server-side session.
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let bare = serde_json::json!({"hook_event_name": "SessionStart"});

        let first = query_session_id(data_dir, "zcode", "session-start", &bare, None);
        let after_stop = query_session_id(data_dir, "zcode", "stop", &bare, None);
        let next_turn = query_session_id(data_dir, "zcode", "pre-tool-use", &bare, None);

        assert!(first.is_some());
        assert_eq!(after_stop, first);
        assert_eq!(next_turn, first);
        assert_eq!(
            stored_session_id(data_dir, AgentKind::Zcode).as_deref(),
            first.as_deref()
        );
    }

    #[test]
    fn late_session_retirement_keeps_the_new_fallback_id() {
        for agent in [AgentKind::Devin, AgentKind::Zcode] {
            let temp = tempfile::tempdir().unwrap();
            let data_dir = temp.path();
            let payload = serde_json::json!({});
            let previous =
                query_session_id(data_dir, agent.as_str(), "session-start", &payload, None);
            let current =
                query_session_id(data_dir, agent.as_str(), "session-start", &payload, None);
            let previous_id = previous.as_deref().unwrap();
            let current_id = current.as_deref().unwrap();
            assert_ne!(previous_id, current_id);

            // The old finalizer matched its own ID before SessionStart
            // published the replacement, then recorded the end afterward.
            let slot = session_id_state_path(data_dir, agent);
            assert_eq!(
                fs::read_to_string(&slot).unwrap(),
                format!("{current_id}\n")
            );
            let retired = slot.with_extension("retired");
            fs::write(&retired, format!("  {previous_id}\r\n")).unwrap();
            assert_eq!(
                query_session_id(data_dir, agent.as_str(), "post-tool-use", &payload, None),
                current
            );

            clear_matching_session_id(data_dir, agent, current_id);
            clear_matching_session_id(data_dir, agent, previous_id);
            assert_eq!(fs::read_to_string(&retired).unwrap(), current_id);
            assert!(stored_session_id(data_dir, agent).is_none());
            fs::write(&retired, format!(" {current_id} \r\n")).unwrap();
            assert!(stored_session_id(data_dir, agent).is_none());
            assert_ne!(
                query_session_id(data_dir, agent.as_str(), "post-tool-use", &payload, None),
                current
            );
        }
    }

    #[test]
    fn zcode_query_session_id_does_not_override_native_payload_id() {
        let tmp = tempfile::tempdir().unwrap();
        let with_session = serde_json::json!({
            "session_id": "zcode-native-session",
            "hook_event_name": "PostToolUse"
        });

        let id = query_session_id(tmp.path(), "zcode", "post-tool-use", &with_session, None);

        assert!(id.is_none());
        assert!(stored_session_id(tmp.path(), AgentKind::Zcode).is_none());
    }

    #[test]
    fn zcode_stop_event_does_not_clear_stored_session_id() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        store_session_id(data_dir, AgentKind::Zcode, "stable-zcode-session");

        // The only hook-side clearing is Devin's session-end; ZCode's stored
        // id is cleared by `finalize-session` (or overwritten by the next
        // session-start), never by Stop.
        let bare = serde_json::json!({"hook_event_name": "Stop"});
        let _ = query_session_id(data_dir, "zcode", "stop", &bare, None);

        assert_eq!(
            stored_session_id(data_dir, AgentKind::Zcode).as_deref(),
            Some("stable-zcode-session")
        );
    }

    /// CodeBuddy's interactive SessionStart can omit `cwd`; the documented
    /// `CODEBUDDY_PROJECT_DIR` fills it, the payload wins over it, and the
    /// hook process's own directory never stands in for either.
    #[test]
    fn codebuddy_missing_cwd_uses_codebuddy_project_dir_only() {
        let bare = serde_json::json!({"hook_event_name": "SessionStart", "source": "startup"});
        let project_dir =
            |name: &str| (name == "CODEBUDDY_PROJECT_DIR").then(|| "env-project".to_owned());
        let process = || Some(PathBuf::from("process-project"));

        assert_eq!(
            resolve_hook_cwd_with("codebuddy", &bare, project_dir, process).as_deref(),
            Some("env-project")
        );
        assert_eq!(
            resolve_hook_cwd_with("codebuddy", &bare, |_| None, process),
            None
        );
        assert_eq!(
            resolve_hook_cwd_with(
                "codebuddy",
                &bare,
                |name| (name == "CODEBUDDY_PROJECT_DIR").then(|| "  ".to_owned()),
                process
            ),
            None
        );
        let with_cwd =
            serde_json::json!({"hook_event_name": "SessionStart", "cwd": "payload-project"});
        assert_eq!(
            resolve_hook_cwd_with("codebuddy", &with_cwd, project_dir, process).as_deref(),
            Some("payload-project")
        );
    }

    /// Qwen Code exports `QWEN_PROJECT_DIR` on every command hook. A missing
    /// payload `cwd` uses that directory; the process cwd is never a fallback.
    #[test]
    fn qwen_code_missing_cwd_uses_qwen_project_dir_only() {
        let bare = serde_json::json!({"hook_event_name": "SessionStart", "source": "startup"});
        let project_dir =
            |name: &str| (name == "QWEN_PROJECT_DIR").then(|| "env-project".to_owned());
        let process = || Some(PathBuf::from("process-project"));

        assert_eq!(
            resolve_hook_cwd_with("qwen-code", &bare, project_dir, process).as_deref(),
            Some("env-project")
        );
        assert_eq!(
            resolve_hook_cwd_with("qwen-code", &bare, |_| None, process),
            None
        );
        let with_cwd =
            serde_json::json!({"hook_event_name": "SessionStart", "cwd": "payload-project"});
        assert_eq!(
            resolve_hook_cwd_with("qwen-code", &with_cwd, project_dir, process).as_deref(),
            Some("payload-project")
        );
        // Another agent never reads CodeBuddy's variable.
        assert_eq!(
            resolve_hook_cwd_with("claude-code", &bare, project_dir, process),
            None
        );
    }

    #[test]
    fn qoder_missing_cwd_uses_qoder_project_dir_only() {
        let bare = serde_json::json!({"hook_event_name": "SessionStart", "source": "startup"});
        let project_dir =
            |name: &str| (name == "QODER_PROJECT_DIR").then(|| "env-project".to_owned());
        let process = || Some(PathBuf::from("process-project"));

        assert_eq!(
            resolve_hook_cwd_with("qoder", &bare, project_dir, process).as_deref(),
            Some("env-project")
        );
        assert_eq!(
            resolve_hook_cwd_with("qoder", &bare, |_| None, process),
            None
        );
        let with_cwd =
            serde_json::json!({"hook_event_name": "SessionStart", "cwd": "payload-project"});
        assert_eq!(
            resolve_hook_cwd_with("qoder", &with_cwd, project_dir, process).as_deref(),
            Some("payload-project")
        );
    }

    #[test]
    fn mcode_missing_cwd_uses_minimax_project_dir_only() {
        let bare = serde_json::json!({"hook_event_name": "SessionStart", "source": "startup"});
        let project_dir =
            |name: &str| (name == "MINIMAX_PROJECT_DIR").then(|| "env-project".to_owned());
        let process = || Some(PathBuf::from("process-project"));

        assert_eq!(
            resolve_hook_cwd_with("mcode", &bare, project_dir, process).as_deref(),
            Some("env-project")
        );
        assert_eq!(
            resolve_hook_cwd_with("mcode", &bare, |_| None, process),
            None
        );
        let with_cwd =
            serde_json::json!({"hook_event_name": "SessionStart", "cwd": "payload-project"});
        assert_eq!(
            resolve_hook_cwd_with("mcode", &with_cwd, project_dir, process).as_deref(),
            Some("payload-project")
        );
        // Another agent never reads MiniMax Code's variable.
        assert_eq!(
            resolve_hook_cwd_with("claude-code", &bare, project_dir, process),
            None
        );
    }

    /// Junie runs `$JUNIE_HOME/config.json` hooks from the config directory and
    /// documents `project_path` and `cwd` only "when the session provides
    /// them" (<https://junie.jetbrains.com/docs/junie-cli-hooks.html>). A
    /// payload without either must stay cwd-less, so the server keeps it on its
    /// session, instead of routing it by the hook process's directory or
    /// another harness's variable.
    #[test]
    fn junie_missing_project_path_and_cwd_uses_no_fallback() {
        let raw = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "cargo test"}
        });
        let cwd = resolve_hook_cwd_with(
            "junie",
            &raw,
            |name| (name == "DEVIN_PROJECT_DIR").then(|| "env-project".into()),
            || Some(PathBuf::from("/home/u/.junie")),
        );
        assert_eq!(cwd, None);

        let with_project = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "cwd": "/home/u/.junie",
            "project_path": "/repo"
        });
        assert_eq!(
            resolve_hook_cwd_with("junie", &with_project, |_| None, || None).as_deref(),
            Some("/repo")
        );
    }

    #[test]
    fn devin_missing_cwd_uses_devin_project_dir_before_process_cwd() {
        let raw = serde_json::json!({
            "hook_event_name": "SessionStart",
            "source": "startup"
        });

        let cwd = resolve_hook_cwd_with(
            "devin",
            &raw,
            |name| (name == "DEVIN_PROJECT_DIR").then(|| "env-project".into()),
            || Some(PathBuf::from("process-project")),
        );

        assert_eq!(cwd.as_deref(), Some("env-project"));
    }

    #[test]
    fn devin_missing_cwd_uses_process_cwd_when_env_is_missing() {
        let raw = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "exec"
        });

        let cwd = resolve_hook_cwd_with(
            "devin",
            &raw,
            |_| None,
            || Some(PathBuf::from("process-project")),
        );

        assert_eq!(cwd.as_deref(), Some("process-project"));
    }

    #[test]
    fn devin_missing_cwd_uses_env_or_process_cwd() {
        let raw = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "exec"
        });

        let from_env = resolve_hook_cwd_with(
            "devin",
            &raw,
            |name| (name == "DEVIN_PROJECT_DIR").then(|| "env-project".into()),
            || Some(PathBuf::from("process-project")),
        );
        let from_process = resolve_hook_cwd_with(
            "devin",
            &raw,
            |_| None,
            || Some(PathBuf::from("process-project")),
        );

        assert_eq!(from_env.as_deref(), Some("env-project"));
        assert_eq!(from_process.as_deref(), Some("process-project"));
    }

    #[test]
    fn devin_payload_cwd_wins_over_fallbacks() {
        let raw = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "cwd": "payload-project"
        });

        let cwd = resolve_hook_cwd_with(
            "devin",
            &raw,
            |name| (name == "DEVIN_PROJECT_DIR").then(|| "env-project".into()),
            || Some(PathBuf::from("process-project")),
        );

        assert_eq!(cwd.as_deref(), Some("payload-project"));
    }

    #[test]
    fn missing_cwd_process_fallback_is_devin_only() {
        let raw = serde_json::json!({"hook_event_name": "PostToolUse"});

        let cwd = resolve_hook_cwd_with(
            "claude-code",
            &raw,
            |_| Some("env-project".into()),
            || Some(PathBuf::from("process-project")),
        );

        assert!(cwd.is_none());
    }

    #[tokio::test]
    async fn devin_post_compaction_summary_without_payload_cwd_uses_same_session() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let spool = hook_spool::spool_dir(&data_dir);
        let summary = "Context compacted: 15000/20000 tokens used";
        let mut stdout = Vec::new();

        run_with_payload(
            Some(data_dir.clone()),
            devin_hook_args("session-start"),
            serde_json::json!({
                "hook_event_name": "SessionStart",
                "source": "startup"
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        run_with_payload(
            Some(data_dir),
            devin_hook_args("post-compaction"),
            serde_json::json!({
                "hook_event_name": "PostCompaction",
                "summary": summary
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        let entries = read_spooled_entries(&spool);
        assert_eq!(entries.len(), 2);
        let first = query_param(&entries[0].url, "session_id").unwrap();
        let second = query_param(&entries[1].url, "session_id").unwrap();
        assert_eq!(first, second);
        assert!(query_param(&entries[1].url, "cwd").is_some());
        assert!(entries[1].body.contains(summary));
    }

    #[tokio::test]
    async fn session_end_run_enqueues_outputs_empty_json_and_spawns_after_enqueue() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let spool = hook_spool::spool_dir(&data_dir);
        let called = std::cell::Cell::new(0);
        let mut stdout = Vec::new();
        let args = HookArgs {
            event: "session-end".into(),
            agent: "claude-code".into(),
            server_url: dead_server_url(),
            auth_token: None,
            project_strategy: None,
            check_capture: false,
            capture_assistant: false,
            expected_profile: None,
            chain_command_b64: None,
            capture_mode: None,
        };

        run_with_payload(
            Some(data_dir.clone()),
            args,
            r#"{"session_id":"s","cwd":"/tmp"}"#.into(),
            &mut stdout,
            |path, _token| {
                assert_eq!(path, data_dir.as_path());
                assert_eq!(hook_spool::spool_len(&spool), 1, "spawn runs after enqueue");
                called.set(called.get() + 1);
                Ok(())
            },
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        assert_eq!(called.get(), 1);
        assert_eq!(
            hook_spool::spool_len(&spool),
            1,
            "session-end must not drain inline"
        );
    }

    #[tokio::test]
    async fn default_boundaries_spawn_background_drainer_after_enqueue() {
        for event in ["stop", "pre-compact", "session-end"] {
            let tmp = tempfile::tempdir().unwrap();
            let data_dir = tmp.path().to_path_buf();
            let spool = hook_spool::spool_dir(&data_dir);
            let called = std::cell::Cell::new(0);
            let mut stdout = Vec::new();
            let args = HookArgs {
                event: event.into(),
                agent: "claude-code".into(),
                server_url: dead_server_url(),
                auth_token: None,
                project_strategy: None,
                check_capture: false,
                capture_assistant: false,
                expected_profile: None,
                chain_command_b64: None,
                capture_mode: None,
            };

            run_with_payload_in_home(
                Some(data_dir.clone()),
                args,
                r#"{"session_id":"s","cwd":"/tmp"}"#.into(),
                &mut stdout,
                |path, _token| {
                    assert_eq!(path, data_dir.as_path());
                    assert_eq!(hook_spool::spool_len(&spool), 1, "spawn runs after enqueue");
                    called.set(called.get() + 1);
                    Ok(())
                },
                None,
                RuntimeEnv::with_process_env_for_tests(&[]),
            )
            .await
            .unwrap();

            assert_eq!(stdout, b"{}\n", "{event} should keep hook stdout clean");
            assert_eq!(called.get(), 1, "{event} should start background drain");
            assert_eq!(
                hook_spool::spool_len(&spool),
                1,
                "{event} must not drain inline"
            );
        }
    }

    /// A hook whose spool cannot be written (DSH runs hook commands in a
    /// sandbox that confines writes to the workspace, #2952) delivers the
    /// event once, directly, instead of dropping it. A writable spool still
    /// queues the event and sends nothing from the hook itself.
    #[tokio::test]
    async fn an_unwritable_spool_delivers_the_event_directly() {
        for writable in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let data_dir = tmp.path().join("data");
            std::fs::create_dir_all(&data_dir).unwrap();
            let spool = hook_spool::spool_dir(&data_dir);
            if !writable {
                // A file where the spool directory belongs: every enqueue fails.
                std::fs::write(&spool, b"").unwrap();
            }
            let (base, mut requests) = serve_requests("202 Accepted", "").await;
            let mut args = devin_hook_args("post-tool-use");
            args.agent = "dsh".into();
            args.server_url = base;
            run_with_payload(
                Some(data_dir.clone()),
                args,
                serde_json::json!({
                    "session_id": "dsh-1",
                    "cwd": tmp.path(),
                    "tool_name": "Bash",
                    "tool_input": {"command": "cargo test"},
                    "tool_response": "ok",
                })
                .to_string(),
                &mut Vec::new(),
                |_, _| Ok(()),
            )
            .await
            .unwrap();
            let request = first_request(&mut requests).await;
            if writable {
                assert_eq!(read_spooled_entries(&spool).len(), 1);
                assert!(request.is_none(), "{request:?}");
            } else {
                let request = request.expect("the event is delivered directly");
                assert!(
                    request.starts_with("POST /hook?event=post-tool-use&agent=dsh"),
                    "{request}"
                );
                assert!(request.contains("cargo test"), "{request}");
            }
        }
    }

    /// A full spool is writable but takes nothing more, so the event gets the
    /// same single direct attempt as with an unwritable one.
    #[tokio::test]
    async fn a_full_spool_delivers_the_event_directly() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let spool = hook_spool::spool_dir(&data_dir);
        std::fs::create_dir_all(&spool).unwrap();
        for index in 0..3 {
            std::fs::write(spool.join(format!("{index}.json")), b"{}").unwrap();
        }
        let (base, mut requests) = serve_requests("202 Accepted", "").await;
        let mut args = devin_hook_args("pre-tool-use");
        args.agent = "dsh".into();
        args.server_url = base;
        run_with_payload(
            Some(data_dir),
            args,
            serde_json::json!({
                "session_id": "dsh-1",
                "cwd": tmp.path(),
                "tool_name": "Bash",
                "tool_input": {"command": "cargo test"},
            })
            .to_string(),
            &mut Vec::new(),
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        let request = first_request(&mut requests).await.unwrap();
        assert!(
            request.starts_with("POST /hook?event=pre-tool-use&agent=dsh"),
            "{request}"
        );
        assert!(requests.try_recv().is_err(), "one attempt only");
        assert_eq!(std::fs::read_dir(&spool).unwrap().count(), 3);
    }

    /// Direct delivery with an OIDC login never refreshes: the data directory
    /// that refused the spool also refuses the rotated token, and the provider
    /// has already retired the stored one (#2952). An expired token sends
    /// nothing; one still valid, even inside the refresh margin, is used as
    /// stored. The provider here accepts connections and never answers, so a
    /// refresh would also hold the hook.
    #[tokio::test]
    async fn direct_delivery_never_refreshes_an_oidc_token() {
        let now_ms = u64::try_from(jiff::Timestamp::now().as_millisecond()).unwrap();
        for (expires_at_ms, delivered) in [(1_000, false), (now_ms + 30_000, true)] {
            let tmp = tempfile::tempdir().unwrap();
            let data_dir = tmp.path().join("data");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::write(hook_spool::spool_dir(&data_dir), b"").unwrap();
            let idp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let idp_url = format!("http://{}", idp.local_addr().unwrap());
            let auth_path = data_dir.join("auth.json");
            OidcToken {
                access: "stored-access".to_string().into(),
                refresh: "stored-refresh".to_string().into(),
                expires_at_ms,
                extra: ai_memory_llm::OidcExtras {
                    issuer: idp_url.clone(),
                    client_id: "cli".into(),
                    token_endpoint: format!("{idp_url}/token"),
                },
            }
            .save(&auth_path)
            .unwrap();
            let before = std::fs::read(&auth_path).unwrap();
            let (base, mut requests) = serve_requests("202 Accepted", "").await;
            let mut args = devin_hook_args("post-tool-use");
            args.agent = "dsh".into();
            args.server_url = base;
            let payload = serde_json::json!({
                "session_id": "dsh-1",
                "cwd": tmp.path(),
                "tool_name": "Bash",
                "tool_input": {"command": "cargo test"},
                "tool_response": "ok",
            })
            .to_string();
            let mut stdout = Vec::new();
            let hook = run_with_payload(
                Some(data_dir.clone()),
                args,
                payload,
                &mut stdout,
                |_, _| Ok(()),
            );
            tokio::time::timeout(Duration::from_secs(5), hook)
                .await
                .expect("the hook must not wait on the identity provider")
                .unwrap();
            let request = first_request(&mut requests).await;
            assert_eq!(request.is_some(), delivered, "{request:?}");
            if let Some(request) = request {
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer stored-access"),
                    "{request}"
                );
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(100), idp.accept())
                    .await
                    .is_err(),
                "the hook contacted the identity provider"
            );
            assert_eq!(std::fs::read(&auth_path).unwrap(), before);
        }
    }

    #[tokio::test]
    async fn post_tool_threshold_spawns_long_budget_background_drainer() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let spool = hook_spool::spool_dir(&data_dir);
        for index in 0..2 {
            hook_spool::enqueue(
                &spool,
                &hook_spool::entry_for(
                    format!("http://127.0.0.1:1/hook?queued={index}"),
                    "{}".into(),
                    None,
                    false,
                ),
            )
            .unwrap();
        }
        let called = std::cell::Cell::new(0);
        let mut stdout = Vec::new();
        let args = HookArgs {
            event: "post-tool-use".into(),
            agent: "claude-code".into(),
            server_url: dead_server_url(),
            auth_token: None,
            project_strategy: None,
            check_capture: false,
            capture_assistant: false,
            expected_profile: None,
            chain_command_b64: None,
            capture_mode: None,
        };

        run_with_payload_in_home(
            Some(data_dir.clone()),
            args,
            r#"{"session_id":"s","cwd":"/tmp","tool_name":"Read","tool_input":{"file_path":"/tmp/example"}}"#.into(),
            &mut stdout,
            |path, _token| {
                assert_eq!(path, data_dir.as_path());
                assert_eq!(hook_spool::spool_len(&spool), 3);
                called.set(called.get() + 1);
                Ok(())
            },
            None,
            RuntimeEnv::with_process_env_for_tests(&[(INCREMENTAL_THRESHOLD_ENV, "3")]),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        assert_eq!(called.get(), 1);
    }

    #[tokio::test]
    async fn ephemeral_drain_delivers_pending_tools_only_at_turn_or_session_end() {
        for boundary in ["stop", "session-end", "AfterAgent"] {
            let tmp = tempfile::tempdir().unwrap();
            let spool = hook_spool::spool_dir(tmp.path());
            let (base, mut requests) = serve_requests("200 OK", r#"{"accepted":2}"#).await;
            for event in ["post-tool-use", boundary] {
                let mut stdout = Vec::new();
                run_with_payload_in_home(
                    Some(tmp.path().to_owned()),
                    claude_args(event, &base),
                    serde_json::json!({"session_id":"s","cwd":tmp.path(),"tool_name":"Read"})
                        .to_string(),
                    &mut stdout,
                    |_, _| panic!("unexpected detached drain on {event}"),
                    None,
                    RuntimeEnv::with_process_env_for_tests(&[(EPHEMERAL_DRAIN_ENV, "1")]),
                )
                .await
                .unwrap();
                assert_eq!(stdout, b"{}\n");
                if event == "post-tool-use" {
                    assert_eq!(hook_spool::spool_len(&spool), 1);
                    assert!(requests.try_recv().is_err());
                }
            }
            let request = requests.try_recv().expect("batch sent before hook exit");
            assert!(request.starts_with("POST /hook/batch"), "{request}");
            assert_eq!(hook_spool::spool_len(&spool), 0, "{boundary}");
        }
    }

    #[tokio::test]
    async fn ephemeral_drain_bounds_a_stalled_server_and_keeps_the_spool() {
        let tmp = tempfile::tempdir().unwrap();
        // TCP connects, but the server never sends an HTTP response.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut stdout = Vec::new();
        let hook = run_with_payload_in_home(
            Some(tmp.path().to_owned()),
            claude_args("session-end", &base),
            serde_json::json!({"session_id":"s","cwd":tmp.path()}).to_string(),
            &mut stdout,
            |_, _| panic!("unexpected detached drain"),
            None,
            RuntimeEnv::with_process_env_for_tests(&[
                (EPHEMERAL_DRAIN_ENV, "1"),
                (DRAIN_TIMEOUT_ENV, "60"),
            ]),
        );
        tokio::time::timeout(Duration::from_millis(1500), hook)
            .await
            .expect("hook exceeded the short drain budget")
            .unwrap();
        assert_eq!(stdout, b"{}\n");
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(tmp.path())), 1);
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .expect("delivery was attempted")
            .unwrap();
    }

    fn zero_hook_args(event: &str, server_url: &str) -> HookArgs {
        HookArgs {
            event: event.into(),
            agent: "zero".into(),
            server_url: server_url.into(),
            auth_token: None,
            project_strategy: None,
            check_capture: false,
            capture_assistant: false,
            expected_profile: None,
            chain_command_b64: None,
            capture_mode: None,
        }
    }

    /// Zero's sandbox kills the detached drainer with the hook (#1172), so its
    /// session-end must deliver before the hook returns.
    #[tokio::test]
    async fn zero_session_end_delivers_in_process_without_a_detached_drainer() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let spool = hook_spool::spool_dir(&data_dir);
        let (base, mut requests) = serve_requests("200 OK", r#"{"accepted":1}"#).await;
        let mut stdout = Vec::new();

        run_with_payload(
            Some(data_dir.clone()),
            zero_hook_args("session-end", &base),
            r#"{"sessionId":"s","cwd":"/tmp"}"#.into(),
            &mut stdout,
            |_, _| panic!("zero's session-end must not spawn a detached drainer"),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        let request = first_request(&mut requests)
            .await
            .expect("drained in-process");
        assert!(request.starts_with("POST /hook/batch"), "{request}");
        assert_eq!(
            hook_spool::spool_len(&spool),
            0,
            "delivered event left the spool"
        );
    }

    /// With the sandbox's network denied the in-process drain fails fast and
    /// the event stays spooled for `hook-drain` or the next session.
    #[tokio::test]
    async fn zero_session_end_without_network_keeps_the_event_spooled() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let spool = hook_spool::spool_dir(&data_dir);
        let refused = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };
        let mut stdout = Vec::new();

        run_with_payload(
            Some(data_dir.clone()),
            zero_hook_args("session-end", &refused),
            r#"{"sessionId":"s","cwd":"/tmp"}"#.into(),
            &mut stdout,
            |_, _| panic!("zero's session-end must not spawn a detached drainer"),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        let entries = read_spooled_entries(&spool);
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].attempts, 0,
            "an unreachable server costs no retry"
        );
    }

    #[tokio::test]
    async fn session_end_run_spawn_failure_keeps_event_queued_and_stdout_clean() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let spool = hook_spool::spool_dir(&data_dir);
        let mut stdout = Vec::new();
        let args = HookArgs {
            event: "session-end".into(),
            agent: "claude-code".into(),
            server_url: dead_server_url(),
            auth_token: None,
            project_strategy: None,
            check_capture: false,
            capture_assistant: false,
            expected_profile: None,
            chain_command_b64: None,
            capture_mode: None,
        };

        run_with_payload(
            Some(data_dir),
            args,
            "{}".into(),
            &mut stdout,
            |_path, _token| Err(std::io::Error::other("spawn failed")),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        assert_eq!(hook_spool::spool_len(&spool), 1);
    }

    #[tokio::test]
    async fn devin_session_end_spools_stored_session_id_then_clears_state() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let spool = hook_spool::spool_dir(&data_dir);
        store_session_id(&data_dir, AgentKind::Devin, "stable-devin-session");
        let mut stdout = Vec::new();
        let args = HookArgs {
            event: "session-end".into(),
            agent: "devin".into(),
            server_url: dead_server_url(),
            auth_token: None,
            project_strategy: None,
            check_capture: false,
            capture_assistant: false,
            expected_profile: None,
            chain_command_b64: None,
            capture_mode: None,
        };

        run_with_payload(
            Some(data_dir.clone()),
            args,
            r#"{"hook_event_name":"SessionEnd"}"#.into(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        assert!(stored_session_id(&data_dir, AgentKind::Devin).is_none());
        let entries: Vec<_> = std::fs::read_dir(&spool)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(entries.len(), 1);
        let entry: hook_spool::SpoolEntry =
            serde_json::from_slice(&std::fs::read(&entries[0]).unwrap()).unwrap();
        assert!(
            entry.url.contains("&session_id=stable-devin-session"),
            "{}",
            entry.url
        );
    }

    #[test]
    fn session_end_spawn_failure_is_returned_for_warning_only() {
        let tmp = tempfile::tempdir().unwrap();
        let err = after_background_drain_event_enqueue(tmp.path(), None, |_path, _token| {
            Err(std::io::Error::other("spawn failed"))
        })
        .unwrap_err();

        assert_eq!(err.kind(), std::io::ErrorKind::Other);
    }

    #[test]
    fn background_drain_event_policy_spawns_without_inline_drain() {
        let tmp = tempfile::tempdir().unwrap();
        let called = std::cell::Cell::new(false);

        after_background_drain_event_enqueue(tmp.path(), None, |path, _token| {
            assert_eq!(path, tmp.path());
            called.set(true);
            Ok(())
        })
        .unwrap();

        assert!(called.get());
    }

    #[test]
    fn timing_accessors_read_the_expected_env_vars() {
        fn one_minute_for(expected_name: &'static str) -> impl FnMut(&str) -> Option<String> {
            move |actual_name| {
                assert_eq!(actual_name, expected_name);
                Some("1".to_string())
            }
        }

        assert_eq!(
            drain_event_timeout_from(one_minute_for(DRAIN_TIMEOUT_ENV)),
            Duration::from_secs(60)
        );
        assert_eq!(
            handoff_timeout_from(one_minute_for(HANDOFF_TIMEOUT_ENV)),
            Duration::from_secs(60)
        );
        assert_eq!(
            start_drain_budget_from(one_minute_for(START_BUDGET_ENV)),
            Duration::from_secs(60)
        );
        assert_eq!(
            background_drain_budget_from(one_minute_for(BACKGROUND_DRAIN_BUDGET_ENV)),
            Duration::from_secs(60)
        );
    }

    #[tokio::test]
    async fn capture_drop_prevents_spool_and_drainer() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".ai-memory.toml"),
            "[capture]\nignore_paths = [\"secret/**\"]\n",
        )
        .unwrap();
        let data_dir = tmp.path().join("data");
        let mut stdout = Vec::new();
        let called = std::cell::Cell::new(false);
        let mut args = devin_hook_args("post-tool-use");
        args.server_url = dead_server_url();
        run_with_payload(Some(data_dir.clone()), args, serde_json::json!({"cwd":tmp.path(),"tool_name":"Edit","tool_input":{"path":"secret/SENTINEL"}}).to_string(), &mut stdout, |_, _| { called.set(true); Ok(()) }).await.unwrap();
        assert_eq!(stdout, b"{}\n");
        assert!(!called.get());
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)), 0);
    }

    /// A shell call's relative arguments name files in the directory the
    /// command runs in, which is not always the directory the event routes by:
    /// Cursor and Antigravity route by their first workspace root but report
    /// the command's directory as `cwd`, and a Codex tool call made outside any
    /// checkout routes by the session's directory. `ignore_paths` must judge
    /// the arguments from where the command ran. Claude Code, whose `cwd` is
    /// both, is the control, and calls on public files must still be kept.
    #[tokio::test]
    async fn capture_exclusions_judge_shell_arguments_from_the_command_directory() {
        let mut wrong = Vec::new();
        for agent in ["claude-code", "cursor", "antigravity-cli", "codex"] {
            for (subdir, command, kept) in [
                ("", "cat secret/token.env", false),
                ("secret", "cat token.env", false),
                ("docs", "cat ../secret/token.env", false),
                ("docs", "cat notes.md", true),
                ("", "cat docs/notes.md", true),
                ("", "ls -la", true),
            ] {
                let tmp = tempfile::tempdir().unwrap();
                let repo = tmp.path().join("repo");
                for dir in [".git", "secret", "docs"] {
                    std::fs::create_dir_all(repo.join(dir)).unwrap();
                }
                std::fs::write(
                    repo.join(".ai-memory.toml"),
                    "[capture]\nignore_paths = [\"secret/**\"]\n",
                )
                .unwrap();
                // Codex: the command runs in a scratch directory outside any
                // checkout, two levels below the checkout's parent, and the
                // event routes by the session's directory (the hook's cwd).
                let scratch = tmp.path().join("scratch").join("deep");
                std::fs::create_dir_all(&scratch).unwrap();
                let (cwd, command) = if agent == "codex" {
                    if !subdir.is_empty() {
                        continue;
                    }
                    (
                        scratch.clone(),
                        command.replacen("cat ", "cat ../../repo/", 1),
                    )
                } else {
                    (repo.join(subdir), command.to_owned())
                };
                let payload = match agent {
                    "antigravity-cli" => serde_json::json!({
                        "cwd": cwd,
                        "workspacePaths": [repo],
                        "conversationId": "c1",
                        "toolCall": {"name": "run_command", "args": {"CommandLine": command}},
                    }),
                    "cursor" => serde_json::json!({
                        "cwd": cwd,
                        "workspace_roots": [repo],
                        "conversation_id": "c1",
                        "tool_name": "Shell",
                        "tool_input": {"command": command},
                        "tool_output": "API_KEY=SENTINEL",
                    }),
                    _ => serde_json::json!({
                        "cwd": cwd,
                        "session_id": "s1",
                        "tool_name": "Bash",
                        "tool_input": {"command": command},
                        "tool_response": "API_KEY=SENTINEL",
                    }),
                };
                let data_dir = tmp.path().join("data");
                let mut args = devin_hook_args("post-tool-use");
                args.agent = agent.into();
                run_with_payload_in_home(
                    Some(data_dir.clone()),
                    args,
                    payload.to_string(),
                    &mut Vec::new(),
                    |_, _| Ok(()),
                    Some(tmp.path().join("home")),
                    RuntimeEnv::with_process_env_for_tests(&[]).with_process_cwd(&repo),
                )
                .await
                .unwrap();
                let spool = hook_spool::spool_dir(&data_dir);
                let spooled = if spool.exists() {
                    read_spooled_entries(&spool).len()
                } else {
                    0
                };
                if (spooled == 1) != kept {
                    wrong.push(format!(
                        "{agent} in `{subdir}` running `{command}`: spooled {spooled}, kept expected {kept}"
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[tokio::test]
    async fn absolute_file_target_uses_destination_scope_and_capture_policy() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let destination = tmp.path().join("destination");
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join(".ai-memory.toml"),
            "workspace = \"shared\"\nproject = \"source\"\n",
        )
        .unwrap();
        std::fs::write(
            destination.join(".ai-memory.toml"),
            "workspace = \"shared\"\nproject = \"destination\"\n[capture]\nignore_paths = [\"secret/**\"]\n",
        )
        .unwrap();
        let data_dir = tmp.path().join("data");

        let mut args = devin_hook_args("post-tool-use");
        args.agent = "claude-code".into();
        let excluded = serde_json::json!({
            "session_id": "cross-project",
            "cwd": source,
            "tool_name": "Edit",
            "tool_input": {"file_path": destination.join("secret/private.txt")},
            "tool_response": {"content": "SENTINEL_MUST_NOT_BE_SPOOLED"}
        });
        run_with_payload(
            Some(data_dir.clone()),
            args,
            excluded.to_string(),
            &mut Vec::new(),
            |_, _| panic!("a dropped tool event must not start a drainer"),
        )
        .await
        .unwrap();
        let spool = hook_spool::spool_dir(&data_dir);
        assert_eq!(hook_spool::spool_len(&spool), 0);

        let mut args = devin_hook_args("post-tool-use");
        args.agent = "claude-code".into();
        let public = serde_json::json!({
            "session_id": "cross-project",
            "cwd": source,
            "tool_name": "Edit",
            "tool_input": {"file_path": destination.join("public.txt")},
            "tool_response": {"content": "public"}
        });
        run_with_payload(
            Some(data_dir),
            args,
            public.to_string(),
            &mut Vec::new(),
            |_, _| panic!("a tool event below the threshold must only spool"),
        )
        .await
        .unwrap();
        let entries = read_spooled_entries(&spool);
        assert_eq!(entries.len(), 1);
        assert_eq!(query_param(&entries[0].url, "workspace"), Some("shared"));
        assert_eq!(query_param(&entries[0].url, "project"), Some("destination"));
        assert_eq!(
            query_param(&entries[0].url, "cwd"),
            Some(url_encode(destination.to_str().unwrap()).as_str())
        );
        let body: serde_json::Value = serde_json::from_str(&entries[0].body).unwrap();
        assert_eq!(body["cwd"], destination.to_string_lossy().as_ref());
    }

    #[tokio::test]
    async fn absolute_file_target_cannot_escape_a_destination_server_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let destination = tmp.path().join("destination");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::write(
            source.join(".ai-memory.toml"),
            "workspace = \"shared\"\nproject = \"source\"\n",
        )
        .unwrap();
        std::fs::write(
            destination.join(".ai-memory.toml"),
            "server = \"unregistered\"\nworkspace = \"shared\"\nproject = \"destination\"\n",
        )
        .unwrap();
        let data_dir = tmp.path().join("data");
        let mut args = devin_hook_args("post-tool-use");
        args.agent = "claude-code".into();
        let raw = serde_json::json!({
            "session_id": "cross-profile",
            "cwd": source,
            "tool_name": "Edit",
            "tool_input": {"file_path": destination.join("public.txt")}
        });

        run_with_payload(
            Some(data_dir.clone()),
            args,
            raw.to_string(),
            &mut Vec::new(),
            |_, _| panic!("a refused destination route must not start a drainer"),
        )
        .await
        .unwrap();

        assert_eq!(
            hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)),
            0,
            "the event must not fall back to the source repository's server"
        );
    }

    #[test]
    fn file_target_routing_refuses_relative_external_and_mixed_project_paths() {
        let tmp = ai_memory_test_support::tempdir_outside_any_checkout();
        let source = tmp.path().join("source");
        let destination = tmp.path().join("destination");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::write(source.join(".ai-memory.toml"), "project = \"source\"\n").unwrap();
        std::fs::write(
            destination.join(".ai-memory.toml"),
            "project = \"destination\"\n",
        )
        .unwrap();
        let cwd = source.to_str().unwrap();
        let relative = serde_json::json!({
            "tool_name": "Edit",
            "tool_input": {"file_path": "../destination/file.txt"}
        });
        assert_eq!(
            tool_location_routing_cwd(AgentKind::ClaudeCode, &relative, cwd),
            None,
            "a relative path cannot independently prove a destination"
        );

        let external_dir = tmp.path().join("not-a-project");
        std::fs::create_dir_all(&external_dir).unwrap();
        let external = serde_json::json!({
            "tool_name": "Edit",
            "tool_input": {"file_path": external_dir.join("file.txt")}
        });
        assert_eq!(
            tool_location_routing_cwd(AgentKind::ClaudeCode, &external, cwd),
            None,
            "an arbitrary absolute path must not mint a project"
        );

        let mixed = serde_json::json!({
            "tool_name": "read",
            "tool_input": {"paths": [
                source.join("one.txt"),
                destination.join("two.txt")
            ]}
        });
        assert_eq!(
            tool_location_routing_cwd(AgentKind::ClaudeCode, &mixed, cwd),
            None,
            "one event cannot be attributed to two projects"
        );
    }

    /// Codex 0.166+ reports a tool call's `workdir` as the event's cwd and
    /// keeps the hook process in the session's directory (openai/codex #57198,
    /// #57203). A workdir in no checkout, existing or already deleted, routes
    /// by that directory instead of minting a project.
    #[test]
    fn codex_tool_cwd_outside_any_checkout_routes_by_the_session_directory() {
        let tmp = ai_memory_test_support::tempdir_outside_any_checkout();
        let session = tmp.path().join("api");
        git2::Repository::init(&session).unwrap();
        let scratch = tmp.path().join("scratch1");
        std::fs::create_dir_all(&scratch).unwrap();
        let expected = Some(session.to_string_lossy().into_owned());
        assert_eq!(
            codex_session_cwd_for_tool(scratch.to_str().unwrap(), || Some(session.clone())),
            expected,
            "a scratch workdir is not a project"
        );
        let gone = tmp.path().join("removed").join("build");
        assert_eq!(
            codex_session_cwd_for_tool(gone.to_str().unwrap(), || Some(session.clone())),
            expected,
            "a workdir that no longer exists is not a project either"
        );
    }

    /// Controls for the Codex workdir rule: a workdir inside the session's
    /// checkout, inside another repository or under another marker keeps the
    /// reported cwd, and so does a report that already is the session's
    /// directory or a process whose directory cannot be read.
    #[test]
    fn codex_tool_cwd_inside_a_checkout_keeps_the_reported_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let session = tmp.path().join("api");
        let subdir = session.join("crates").join("core");
        git2::Repository::init(&session).unwrap();
        std::fs::create_dir_all(&subdir).unwrap();
        let sibling = tmp.path().join("web");
        git2::Repository::init(&sibling).unwrap();
        let marked = repo_with_marker(tmp.path(), "notes", "project = \"notes\"\n");
        for reported in [&subdir, &sibling, &marked, &session] {
            assert_eq!(
                codex_session_cwd_for_tool(reported.to_str().unwrap(), || Some(session.clone())),
                None,
                "{} keeps its own cwd",
                reported.display()
            );
        }
        let scratch = tmp.path().join("scratch1");
        std::fs::create_dir_all(&scratch).unwrap();
        assert_eq!(
            codex_session_cwd_for_tool(scratch.to_str().unwrap(), || None),
            None,
            "without the process directory the reported cwd stays"
        );
    }

    /// Run one Codex hook event as a process started in `session_dir` would.
    async fn run_codex(data_dir: &Path, event: &str, payload: String, session_dir: &Path) {
        let mut args = devin_hook_args(event);
        args.agent = "codex".into();
        run_with_payload_in_home(
            Some(data_dir.to_path_buf()),
            args,
            payload,
            &mut Vec::new(),
            |_, _| Ok(()),
            None,
            RuntimeEnv::default().with_process_cwd(session_dir),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn codex_session_end_reads_totals_beyond_the_live_batch_from_the_payload_rollout() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("rollout.jsonl");
        let mut rows = String::new();
        for n in 1..=300 {
            let row = serde_json::json!({
                "type": "event_msg", "payload": {"type": "token_count", "info": {
                    "total_token_usage": {"input_tokens": 100 * n, "output_tokens": 10 * n}
                }}
            });
            rows.push_str(&row.to_string());
            rows.push('\n');
        }
        std::fs::write(&path, rows).unwrap();
        for field in ["transcript_path", "rollout_path"] {
            let data = tmp.path().join(field);
            let payload = serde_json::json!({
                "session_id": "codex-backlog", "cwd": tmp.path(), (field): path
            });
            run_codex(&data, "session-end", payload.to_string(), tmp.path()).await;
            let entries = take_spooled_entries(&data);
            let body: serde_json::Value = serde_json::from_str(&entries[0].body).unwrap();
            assert_eq!(
                body["_ai_memory_usage_calls"].as_array().unwrap().len(),
                256
            );
            assert_eq!(body["_ai_memory_usage"]["input_tokens"], 30_000, "{field}");
            assert_eq!(body["_ai_memory_usage"]["output_tokens"], 3_000, "{field}");
        }
    }

    /// Without a reported rollout, session-end finds it under the
    /// `CODEX_HOME` of the captured environment, never the live one
    /// (invariant #1). A missing or FIFO payload path falls back the same way.
    #[tokio::test]
    async fn codex_session_end_finds_the_rollout_under_the_captured_codex_home() {
        let tmp = tempfile::tempdir().unwrap();
        let codex_home = tmp.path().join("codex-home");
        let day = codex_home.join("sessions/2026/12/27");
        std::fs::create_dir_all(&day).unwrap();
        let row = serde_json::json!({
            "type": "event_msg", "payload": {"type": "token_count", "info": {
                "total_token_usage": {"input_tokens": 70, "output_tokens": 7}
            }}
        });
        std::fs::write(
            day.join("rollout-2026-12-27T00-00-00-codex-home-session.jsonl"),
            format!("{row}\n"),
        )
        .unwrap();
        let usage = |payload: serde_json::Value, env: RuntimeEnv| async move {
            let data = tempfile::tempdir().unwrap();
            let mut args = devin_hook_args("session-end");
            args.agent = "codex".into();
            run_with_payload_in_home(
                Some(data.path().to_path_buf()),
                args,
                payload.to_string(),
                &mut Vec::new(),
                |_, _| Ok(()),
                None,
                env,
            )
            .await
            .unwrap();
            let entries = take_spooled_entries(data.path());
            let body: serde_json::Value = serde_json::from_str(&entries[0].body).unwrap();
            body["_ai_memory_usage"]["input_tokens"].as_u64()
        };
        let captured = || {
            RuntimeEnv::with_process_env_for_tests(&[("CODEX_HOME", codex_home.to_str().unwrap())])
                .with_process_cwd(tmp.path())
        };
        let payload = serde_json::json!({"session_id": "codex-home-session", "cwd": tmp.path()});
        assert_eq!(usage(payload.clone(), captured()).await, Some(70));
        let mut missing = payload.clone();
        missing["transcript_path"] = tmp.path().join("gone.jsonl").to_str().unwrap().into();
        assert_eq!(usage(missing, captured()).await, Some(70));
        #[cfg(unix)]
        {
            let fifo = tmp.path().join("fifo.jsonl");
            assert!(
                std::process::Command::new("mkfifo")
                    .arg(&fifo)
                    .status()
                    .unwrap()
                    .success()
            );
            let mut special = payload.clone();
            special["transcript_path"] = fifo.to_str().unwrap().into();
            assert_eq!(usage(special, captured()).await, Some(70));
        }
        // Control: the same rollout is not found when only the live
        // environment could name its home.
        let uncaptured = RuntimeEnv::default().with_process_cwd(tmp.path());
        assert_eq!(usage(payload, uncaptured).await, None);
    }

    /// A Codex `PostToolUse` whose reported cwd is the command's workdir.
    fn codex_tool_payload(cwd: &Path, call: &str, command: &str) -> String {
        serde_json::json!({
            "session_id": "codex-session",
            "cwd": cwd,
            "hook_event_name": "PostToolUse",
            "turn_id": "turn-1",
            "tool_name": "Bash",
            "tool_use_id": call,
            "tool_input": {"command": command},
            "tool_response": "SENTINEL_OUTPUT"
        })
        .to_string()
    }

    /// End to end through the native hook: a Codex tool event that ran in a
    /// scratch directory is spooled with the session's directory as its cwd,
    /// one that ran in another checkout keeps that checkout, and another
    /// agent's scratch cwd is left as reported.
    #[tokio::test]
    async fn codex_tool_event_from_a_scratch_workdir_spools_the_session_directory() {
        let tmp = ai_memory_test_support::tempdir_outside_any_checkout();
        let session = tmp.path().join("api");
        git2::Repository::init(&session).unwrap();
        let scratch = tmp.path().join("scratch1");
        std::fs::create_dir_all(&scratch).unwrap();
        let checkout = tmp.path().join("web");
        git2::Repository::init(&checkout).unwrap();
        let spooled_cwd = |data_dir: &Path| {
            let entries = spooled_entries(data_dir);
            assert_eq!(entries.len(), 1, "one event spooled");
            let body: serde_json::Value = serde_json::from_str(&entries[0].body).unwrap();
            (
                body["cwd"].as_str().unwrap().to_owned(),
                entries[0].url.clone(),
            )
        };

        let data = tmp.path().join("data-scratch");
        run_codex(
            &data,
            "post-tool-use",
            codex_tool_payload(&scratch, "call-scratch", "ls"),
            &session,
        )
        .await;
        let (cwd, url) = spooled_cwd(&data);
        assert_eq!(cwd, session.to_string_lossy());
        assert!(
            !url.contains("scratch1"),
            "the route must not name the scratch directory: {url}"
        );

        let data = tmp.path().join("data-checkout");
        run_codex(
            &data,
            "post-tool-use",
            codex_tool_payload(&checkout, "call-checkout", "ls"),
            &session,
        )
        .await;
        assert_eq!(spooled_cwd(&data).0, checkout.to_string_lossy());

        let data = tmp.path().join("data-other-agent");
        let mut args = devin_hook_args("post-tool-use");
        args.agent = "claude-code".into();
        run_with_payload_in_home(
            Some(data.clone()),
            args,
            codex_tool_payload(&scratch, "call-other", "ls"),
            &mut Vec::new(),
            |_, _| Ok(()),
            None,
            RuntimeEnv::default().with_process_cwd(&session),
        )
        .await
        .unwrap();
        assert_eq!(spooled_cwd(&data).0, scratch.to_string_lossy());
    }

    /// Adversarial: a Codex tool call that ran in a scratch directory belongs
    /// to the session's checkout, so that checkout's routing governs it.
    /// Before the workdir rule it reported the scratch directory, which has no
    /// marker, so a checkout whose marker names a server profile had the call
    /// delivered to the install default instead. An unregistered profile now
    /// drops the call; a plainly marked checkout is the control and spools it
    /// under its own scope.
    #[tokio::test]
    async fn codex_scratch_workdir_cannot_escape_the_session_checkout_routing() {
        let tmp = ai_memory_test_support::tempdir_outside_any_checkout();
        let scratch = tmp.path().join("scratch1");
        std::fs::create_dir_all(&scratch).unwrap();
        let routed_away = repo_with_marker(tmp.path(), "routed", "server = \"nobody\"\n");
        let marked = repo_with_marker(tmp.path(), "marked", "project = \"marked\"\n");

        let data = tmp.path().join("data-routed");
        run_codex(
            &data,
            "post-tool-use",
            codex_tool_payload(&scratch, "call-routed", "ls"),
            &routed_away,
        )
        .await;
        assert!(
            spooled_entries(&data).is_empty(),
            "a call from a checkout routed to an unregistered profile must not \
             fall back to the install-default server"
        );

        let data = tmp.path().join("data-marked");
        run_codex(
            &data,
            "post-tool-use",
            codex_tool_payload(&scratch, "call-marked", "ls"),
            &marked,
        )
        .await;
        let entries = spooled_entries(&data);
        assert_eq!(entries.len(), 1, "the control is spooled");
        assert!(
            entries[0].url.contains("project=marked"),
            "the control routes by the session's marker: {}",
            entries[0].url
        );
    }

    /// Spool one native hook event and return what reached the spool.
    async fn spool_one(
        data_dir: &Path,
        agent: &str,
        capture_mode: Option<crate::cli::CaptureModeArg>,
        raw: &serde_json::Value,
    ) -> Vec<hook_spool::SpoolEntry> {
        let mut args = devin_hook_args("post-tool-use");
        args.agent = agent.into();
        args.capture_mode = capture_mode;
        // An empty environment: a suite run from a Hermes terminal inherits
        // its TERMINAL_CWD, which would reroute the Hermes cases.
        run_with_payload_in_home(
            Some(data_dir.to_path_buf()),
            args,
            raw.to_string(),
            &mut Vec::new(),
            |_, _| panic!("a tool event below the threshold must only spool"),
            home_dir(),
            RuntimeEnv::default(),
        )
        .await
        .unwrap();
        let spool = hook_spool::spool_dir(data_dir);
        if spool.exists() {
            read_spooled_entries(&spool)
        } else {
            Vec::new()
        }
    }

    /// Hermes reports its own process cwd (usually `~`) on every tool event and
    /// points each call at a repository through `workdir` or `path` (#1199).
    /// Under allowlist mode the process cwd has no marker, so the tool's own
    /// absolute location must find the repository's marker.
    #[tokio::test]
    async fn hermes_tool_location_finds_the_marker_the_process_cwd_lacks() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo = home.join("dev").join("some-repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join(".ai-memory.toml"),
            "workspace = \"w\"\nproject = \"some-repo\"\n",
        )
        .unwrap();
        let allowlist = Some(crate::cli::CaptureModeArg::Allowlist);
        let event = |tool: &str, input: serde_json::Value| {
            serde_json::json!({
                "hook_event_name": "post_tool_call",
                "tool_name": tool,
                "tool_input": input,
                "session_id": "hermes-session",
                "cwd": home,
                "extra": {"tool_call_id": "call-1", "status": "ok"}
            })
        };

        for (name, raw) in [
            (
                "terminal workdir",
                event(
                    "terminal",
                    serde_json::json!({"command": "git status", "workdir": repo}),
                ),
            ),
            (
                "file path",
                event(
                    "read_file",
                    serde_json::json!({"path": repo.join("README.md")}),
                ),
            ),
            (
                "search directory",
                event(
                    "search_files",
                    serde_json::json!({"pattern": "fn", "path": repo}),
                ),
            ),
        ] {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            let entries = spool_one(&data_dir, "hermes", allowlist, &raw).await;
            assert_eq!(entries.len(), 1, "{name}");
            assert_eq!(
                query_param(&entries[0].url, "project"),
                Some("some-repo"),
                "{name}"
            );
            let body: serde_json::Value = serde_json::from_str(&entries[0].body).unwrap();
            assert_eq!(body["cwd"], repo.to_string_lossy().as_ref(), "{name}");
        }

        // Controls: a command with no location, or a relative one Hermes
        // resolves against a session cwd the payload never carries, still
        // belongs to the unmarked process cwd and is not captured.
        for (name, raw) in [
            (
                "no workdir",
                event("terminal", serde_json::json!({"command": "git status"})),
            ),
            (
                "relative workdir",
                event(
                    "terminal",
                    serde_json::json!({"command": "git status", "workdir": "dev/some-repo"}),
                ),
            ),
            (
                "relative search",
                event(
                    "search_files",
                    serde_json::json!({"pattern": "fn", "path": "."}),
                ),
            ),
        ] {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            assert!(
                spool_one(&data_dir, "hermes", allowlist, &raw)
                    .await
                    .is_empty(),
                "{name}"
            );
        }
    }

    /// A shell `workdir` reroute lands under the destination's exclusions: a
    /// command reading an ignored path there is dropped, a public one is kept.
    #[tokio::test]
    async fn workdir_reroute_applies_the_destination_capture_policy() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join(".ai-memory.toml"),
            "project = \"repo\"\n[capture]\nignore_paths = [\"secret/**\"]\n",
        )
        .unwrap();
        for (command, spooled) in [("cat secret/token.txt", 0), ("cat README.md", 1)] {
            let raw = serde_json::json!({
                "tool_name": "terminal",
                "tool_input": {"command": command, "workdir": repo},
                "tool_response": "SENTINEL_CONTENT",
                "session_id": "hermes-session",
                "cwd": home,
            });
            let data_dir = tmp.path().join(format!("data-{spooled}"));
            assert_eq!(
                spool_one(&data_dir, "hermes", None, &raw).await.len(),
                spooled,
                "{command}"
            );
        }
    }

    /// Adversarial: a reroute must never escape the payload cwd's own
    /// `ignore_paths`. The source excludes a path outside its checkout and a
    /// path inside it; a file tool targeting the first, or a shell command
    /// naming the second while its `workdir` points at another project, would
    /// otherwise be judged only by the destination's (inactive) policy and
    /// spooled. Controls: the same tools on public paths still reroute.
    #[tokio::test]
    async fn a_reroute_cannot_escape_the_source_capture_exclusions() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let vault = tmp.path().join("vault");
        let other = tmp.path().join("other");
        for dir in [&source, &vault, &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(
            source.join(".ai-memory.toml"),
            format!(
                "project = \"source\"\n[capture]\nignore_paths = [\"secret/**\", {:?}]\n",
                format!("{}/**", vault.display())
            ),
        )
        .unwrap();
        std::fs::write(vault.join(".ai-memory.toml"), "project = \"vault\"\n").unwrap();
        std::fs::write(other.join(".ai-memory.toml"), "project = \"other\"\n").unwrap();
        let bash = |command: String| {
            serde_json::json!({
                "session_id": "escape",
                "cwd": source,
                "tool_name": "Bash",
                "tool_input": {"command": command, "workdir": other},
                "tool_response": {"stdout": "SENTINEL_MUST_NOT_BE_SPOOLED"}
            })
        };
        let read = |path: PathBuf| {
            serde_json::json!({
                "session_id": "escape",
                "cwd": source,
                "tool_name": "Read",
                "tool_input": {"file_path": path},
                "tool_response": {"content": "SENTINEL_MUST_NOT_BE_SPOOLED"}
            })
        };

        for (name, raw) in [
            ("file outside the source", read(vault.join("key.md"))),
            (
                "shell naming a source file",
                bash(format!("cat {}", source.join("secret/token.txt").display())),
            ),
        ] {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            assert!(
                spool_one(&data_dir, "claude-code", None, &raw)
                    .await
                    .is_empty(),
                "{name}: the source exclusion must still drop the event"
            );
        }

        for (name, raw, project) in [
            ("public file", read(other.join("readme.md")), "other"),
            ("public shell", bash("git status".to_owned()), "other"),
        ] {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            let entries = spool_one(&data_dir, "claude-code", None, &raw).await;
            assert_eq!(entries.len(), 1, "{name}");
            assert_eq!(
                query_param(&entries[0].url, "project"),
                Some(project),
                "{name}"
            );
        }
    }

    /// Adversarial: checkout A's `ignore_paths` hold for a call made from
    /// checkout B or from an unmarked directory, by a shell argument
    /// (relative or absolute) or a file tool, whatever B's own policy says.
    /// Controls: A's public files, and B's own files, are still captured.
    #[tokio::test]
    async fn another_checkouts_exclusions_hold_for_a_call_made_elsewhere() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        let bare = tmp.path().join("unmarked");
        let broken = tmp.path().join("broken");
        for dir in [&a, &b, &bare, &broken] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(
            a.join(".ai-memory.toml"),
            "project = \"a\"\n[capture]\nignore_paths = [\"secrets.env\"]\n",
        )
        .unwrap();
        std::fs::write(b.join(".ai-memory.toml"), "project = \"b\"\n").unwrap();
        std::fs::write(broken.join(".ai-memory.toml"), "[capture\n").unwrap();
        let event = |agent_cwd: &Path, tool: &str, input: serde_json::Value| {
            serde_json::json!({
                "session_id": "cross",
                "cwd": agent_cwd,
                "tool_name": tool,
                "tool_input": input,
                "tool_response": {"stdout": "SENTINEL_MUST_NOT_BE_SPOOLED"}
            })
        };
        let secret = a.join("secrets.env");
        let cases = [
            (
                "relative shell",
                "claude-code",
                event(
                    &b,
                    "Bash",
                    serde_json::json!({"command": "cat ../a/secrets.env"}),
                ),
            ),
            (
                "absolute shell",
                "claude-code",
                event(
                    &b,
                    "Bash",
                    serde_json::json!({"command": format!("cat {}", secret.display())}),
                ),
            ),
            (
                "unmarked hermes terminal",
                "hermes",
                event(
                    &bare,
                    "terminal",
                    serde_json::json!({"command": format!("cat {}", secret.display())}),
                ),
            ),
            (
                "glob shell",
                "claude-code",
                event(&b, "Bash", serde_json::json!({"command": "cat ../a/*.env"})),
            ),
        ];
        for (name, agent, raw) in cases {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            assert!(
                spool_one(&data_dir, agent, None, &raw).await.is_empty(),
                "{name}: A's exclusion must drop the event"
            );
        }
        // A broken marker over the target fails closed: metadata-only.
        let raw = event(
            &b,
            "Bash",
            serde_json::json!({"command": "cat ../broken/x.md"}),
        );
        let entries = spool_one(&tmp.path().join("data-broken"), "claude-code", None, &raw).await;
        assert_eq!(entries.len(), 1);
        assert!(
            !entries[0].body.contains("SENTINEL_MUST_NOT_BE_SPOOLED"),
            "{}",
            entries[0].body
        );
        assert!(
            entries[0].body.contains("\"metadata-only\""),
            "{}",
            entries[0].body
        );
        // More markers than the bound is unprovable: metadata-only.
        let mut many = String::from("cat");
        for index in 0..=MAX_FOREIGN_MARKERS {
            let dir = tmp.path().join(format!("m{index}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(".ai-memory.toml"), "project = \"m\"\n").unwrap();
            many.push_str(&format!(" ../m{index}/x.md"));
        }
        let raw = event(&b, "Bash", serde_json::json!({"command": many}));
        let entries = spool_one(&tmp.path().join("data-many"), "claude-code", None, &raw).await;
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].body.contains("SENTINEL_MUST_NOT_BE_SPOOLED"));
        // Controls.
        for (name, raw) in [
            (
                "public shell",
                event(
                    &b,
                    "Bash",
                    serde_json::json!({"command": "cat ../a/public.md README.md"}),
                ),
            ),
            (
                "own file",
                event(
                    &b,
                    "Bash",
                    serde_json::json!({"command": "cat secrets.env"}),
                ),
            ),
            (
                "few markers",
                event(
                    &b,
                    "Bash",
                    serde_json::json!({"command": "cat ../m0/x.md ../m1/x.md"}),
                ),
            ),
        ] {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            let entries = spool_one(&data_dir, "claude-code", None, &raw).await;
            assert_eq!(entries.len(), 1, "{name}");
            assert!(
                entries[0].body.contains("SENTINEL_MUST_NOT_BE_SPOOLED"),
                "{name}"
            );
        }
    }

    /// Adversarial: a Claude Code shell call made from checkout B whose
    /// command line names no path, but which changed a file checkout A
    /// ignores (`tool_response.bashEditDiff`), answers to A's `ignore_paths`
    /// like a file tool's target. Controls: the same call changing A's public
    /// file is captured whole, and so is one whose list does not fit Claude
    /// Code's documented shape, since B ignores nothing.
    #[tokio::test]
    async fn another_checkouts_exclusions_hold_for_a_file_a_claude_code_call_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        for dir in [&a, &b] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(
            a.join(".ai-memory.toml"),
            "project = \"a\"\n[capture]\nignore_paths = [\"secrets.env\"]\n",
        )
        .unwrap();
        std::fs::write(b.join(".ai-memory.toml"), "project = \"b\"\n").unwrap();
        let event = |changed: serde_json::Value| {
            serde_json::json!({
                "session_id": "edited",
                "cwd": b,
                "tool_name": "Bash",
                "tool_input": {"command": "make gen"},
                "tool_response": {
                    "stdout": "SENTINEL_MUST_NOT_BE_SPOOLED",
                    "stderr": "",
                    "interrupted": false,
                    "bashEditDiff": {"changedFiles": [changed], "files": [], "moreFiles": 0},
                },
            })
        };
        let secret = event(serde_json::json!(a.join("secrets.env")));
        assert!(
            spool_one(
                &tmp.path().join("data-secret"),
                "claude-code",
                None,
                &secret
            )
            .await
            .is_empty(),
            "A's exclusion must drop the event"
        );
        for (name, changed) in [
            ("public", serde_json::json!(a.join("public.md"))),
            (
                "unreadable",
                serde_json::json!({"path": a.join("secrets.env")}),
            ),
        ] {
            let data_dir = tmp.path().join(format!("data-{name}"));
            let entries = spool_one(&data_dir, "claude-code", None, &event(changed)).await;
            assert_eq!(entries.len(), 1, "{name}");
            assert!(
                entries[0].body.contains("SENTINEL_MUST_NOT_BE_SPOOLED"),
                "{name}: {}",
                entries[0].body
            );
        }
    }

    /// Adversarial: checkout A's `ignore_paths` also hold for a call from a
    /// sibling checkout or an unmarked parent that reaches A through glob
    /// syntax in a directory segment, through a search/list tool's path or
    /// glob, or through an `apply_patch` header; glob syntax the lookup
    /// cannot follow, and a file tool whose target cannot be read, fail
    /// closed. Controls: public files, the event's own files and searches,
    /// and ordinary globs are still captured whole.
    #[tokio::test]
    async fn globs_searches_and_unreadable_targets_answer_to_another_checkout() {
        let tmp = ai_memory_test_support::tempdir_outside_any_checkout();
        let parent = tmp.path().join("work");
        let a = parent.join("a");
        let b = parent.join("b");
        for dir in [&a, &b, &b.join("src")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(
            a.join(".ai-memory.toml"),
            "project = \"a\"\n[capture]\nignore_paths = [\"secrets.env\"]\n",
        )
        .unwrap();
        std::fs::write(b.join(".ai-memory.toml"), "project = \"b\"\n").unwrap();
        let event = |agent_cwd: &Path, tool: &str, input: serde_json::Value| {
            serde_json::json!({
                "session_id": "cross-glob",
                "cwd": agent_cwd,
                "tool_name": tool,
                "tool_input": input,
                "tool_response": {"stdout": "SENTINEL_MUST_NOT_BE_SPOOLED"}
            })
        };
        let bash = |agent_cwd: &Path, command: &str| {
            event(agent_cwd, "Bash", serde_json::json!({"command": command}))
        };
        let attacks = [
            (
                "sibling star",
                "claude-code",
                bash(&b, "cat ../*/secrets.env"),
            ),
            (
                "parent star",
                "claude-code",
                bash(&parent, "cat */secrets.env"),
            ),
            ("brace", "claude-code", bash(&b, "cat ../{a,c}/secrets.env")),
            ("bracket", "claude-code", bash(&b, "cat ../[a]/secrets.env")),
            ("globstar", "claude-code", bash(&b, "cat ../**/secrets.env")),
            (
                "spanning brace",
                "claude-code",
                bash(&b, "cat ../{a/x,c}/secrets.env"),
            ),
            (
                "grep path",
                "claude-code",
                event(
                    &b,
                    "Grep",
                    serde_json::json!({"pattern": "KEY", "path": "../a/secrets.env", "output_mode": "content"}),
                ),
            ),
            (
                "glob pattern",
                "claude-code",
                event(&b, "Glob", serde_json::json!({"pattern": "../a/*.env"})),
            ),
            (
                "grep filter from the parent",
                "claude-code",
                event(
                    &parent,
                    "Grep",
                    serde_json::json!({"pattern": "KEY", "glob": "*/secrets.env"}),
                ),
            ),
            (
                "gemini search",
                "gemini-cli",
                event(
                    &b,
                    "search_file_content",
                    serde_json::json!({"pattern": "KEY", "dir_path": "../a"}),
                ),
            ),
            (
                "patch header",
                "codex",
                event(
                    &b,
                    "apply_patch",
                    serde_json::json!({"command": "*** Begin Patch\n*** Update File: ../a/secrets.env\n+KEY\n*** End Patch"}),
                ),
            ),
            (
                "unreadable target",
                "claude-code",
                event(&parent, "Read", serde_json::json!({})),
            ),
        ];
        for (name, agent, raw) in attacks {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            let entries = spool_one(&data_dir, agent, None, &raw).await;
            assert!(
                entries
                    .iter()
                    .all(|entry| !entry.body.contains("SENTINEL_MUST_NOT_BE_SPOOLED")),
                "{name}: {entries:?}"
            );
        }
        let controls = [
            ("public glob", "claude-code", bash(&b, "cat ../*/public.md")),
            ("own glob", "claude-code", bash(&b, "ls src/*")),
            (
                "own globstar",
                "claude-code",
                bash(&b, "cat src/**/main.rs"),
            ),
            (
                "own grep",
                "claude-code",
                event(
                    &b,
                    "Grep",
                    serde_json::json!({"pattern": "KEY", "path": "src"}),
                ),
            ),
            (
                "own glob tool",
                "claude-code",
                event(&b, "Glob", serde_json::json!({"pattern": "**/*.rs"})),
            ),
            (
                "public grep",
                "claude-code",
                event(
                    &parent,
                    "Grep",
                    serde_json::json!({"pattern": "KEY", "path": "b"}),
                ),
            ),
            (
                "own patch",
                "codex",
                event(
                    &b,
                    "apply_patch",
                    serde_json::json!({"command": "*** Begin Patch\n*** Add File: src/x.rs\n+fn x() {}\n*** End Patch"}),
                ),
            ),
        ];
        for (name, agent, raw) in controls {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            let entries = spool_one(&data_dir, agent, None, &raw).await;
            assert_eq!(entries.len(), 1, "{name}");
            assert!(
                entries[0].body.contains("SENTINEL_MUST_NOT_BE_SPOOLED"),
                "{name}: {}",
                entries[0].body
            );
        }
    }

    /// Regression: a glob rooted inside the event's own checkout is not
    /// walked, so a monorepo with more matching directories than the walk's
    /// bounds keeps its ordinary commands whole, with or without a policy of
    /// its own (a search tool under an active policy is dropped by the search
    /// rule, not by the walk). The sibling-checkout attack still drops.
    #[tokio::test]
    async fn a_monorepo_glob_inside_the_own_checkout_is_not_walked() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let mono = work.join("mono");
        let a = work.join("a");
        std::fs::create_dir_all(mono.join(".git")).unwrap();
        std::fs::create_dir_all(mono.join("log")).unwrap();
        for index in 0..300 {
            let package = mono.join("packages").join(format!("p{index}"));
            std::fs::create_dir_all(package.join("src")).unwrap();
            std::fs::write(package.join("package.json"), "{}").unwrap();
            std::fs::create_dir_all(mono.join("node_modules").join(format!("m{index}"))).unwrap();
        }
        const _: () = assert!(300 > MAX_GLOB_DIRECTORIES);
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(
            a.join(".ai-memory.toml"),
            "project = \"a\"\n[capture]\nignore_paths = [\"secrets.env\"]\n",
        )
        .unwrap();
        let event = |tool: &str, input: serde_json::Value| {
            serde_json::json!({
                "session_id": "monorepo",
                "cwd": mono,
                "tool_name": tool,
                "tool_input": input,
                "tool_response": {"stdout": "SENTINEL_MUST_NOT_BE_SPOOLED"}
            })
        };
        let bash = |command: &str| event("Bash", serde_json::json!({"command": command}));
        let shell = [
            "cat packages/*/package.json",
            "ls packages/*/src",
            "du -sh packages/*",
            "ls node_modules/*/package.json",
            "for f in packages/*/package.json; do echo $f; done",
            "tail -n 50 log/*.log",
        ];
        let searches = [
            event(
                "Glob",
                serde_json::json!({"pattern": "packages/*/package.json"}),
            ),
            event(
                "Grep",
                serde_json::json!({"pattern": "x", "path": "packages", "glob": "*/package.json"}),
            ),
        ];
        for policy in [None, Some("[capture]\nignore_paths = [\"private/**\"]\n")] {
            if let Some(text) = policy {
                std::fs::write(mono.join(".ai-memory.toml"), text).unwrap();
            }
            let label = if policy.is_some() { "active" } else { "none" };
            for (index, command) in shell.iter().enumerate() {
                let data_dir = tmp.path().join(format!("data-{label}-shell-{index}"));
                let entries = spool_one(&data_dir, "claude-code", None, &bash(command)).await;
                assert_eq!(entries.len(), 1, "{label}: {command}");
                assert!(
                    entries[0].body.contains("SENTINEL_MUST_NOT_BE_SPOOLED"),
                    "{label}: {command}: {}",
                    entries[0].body
                );
            }
            for (index, raw) in searches.iter().enumerate() {
                let data_dir = tmp.path().join(format!("data-{label}-search-{index}"));
                let entries = spool_one(&data_dir, "claude-code", None, raw).await;
                if policy.is_some() {
                    assert!(entries.is_empty(), "{label}: {raw}");
                } else {
                    assert_eq!(entries.len(), 1, "{label}: {raw}");
                    assert!(
                        entries[0].body.contains("SENTINEL_MUST_NOT_BE_SPOOLED"),
                        "{label}: {raw}: {}",
                        entries[0].body
                    );
                }
            }
            for (index, command) in ["cat ../*/secrets.env", "cat ../a/*.env"]
                .iter()
                .enumerate()
            {
                let data_dir = tmp.path().join(format!("data-{label}-attack-{index}"));
                let entries = spool_one(&data_dir, "claude-code", None, &bash(command)).await;
                assert!(
                    entries
                        .iter()
                        .all(|entry| !entry.body.contains("SENTINEL_MUST_NOT_BE_SPOOLED")),
                    "{label}: {command}: {entries:?}"
                );
            }
        }
    }

    /// A walk outside the event's own checkout stops, unprovable, past its
    /// directory bound (counted while a `**` lists, not after) or its time
    /// budget; under both it still finds a marker it reaches in time.
    #[test]
    fn a_glob_walk_outside_the_checkout_stops_at_its_bounds() {
        let tmp = tempfile::tempdir().unwrap();
        let wide = tmp.path().join("wide");
        for index in 0..=MAX_GLOB_DIRECTORIES {
            std::fs::create_dir_all(wide.join(format!("d{index}"))).unwrap();
        }
        let narrow = tmp.path().join("narrow");
        std::fs::create_dir_all(narrow.join("x").join("y")).unwrap();
        std::fs::write(narrow.join("x").join(".ai-memory.toml"), "").unwrap();
        let fast = || GlobBudget::with_clock(MAX_GLOB_TIME, Box::new(|| Duration::ZERO));
        assert_eq!(
            fast().markers_below(&wide, &[GlobStep::AnyDepth], None),
            None
        );
        // The bound stops a deep tree's listing early, not after all of it.
        let deep = tmp.path().join("deep");
        for outer in 0..64 {
            for inner in 0..64 {
                std::fs::create_dir_all(deep.join(format!("d{outer}/e{inner}"))).unwrap();
            }
        }
        let mut budget = fast();
        assert_eq!(
            budget.markers_below(&deep, &[GlobStep::AnyDepth], None),
            None
        );
        assert!(budget.entries < 1_024, "{}", budget.entries);
        assert_eq!(
            fast().markers_below(&narrow, &[GlobStep::AnyDepth], None),
            Some(vec![narrow.join("x").join(".ai-memory.toml")])
        );
        // Inside the event's own checkout nothing is walked at all.
        assert_eq!(
            fast().markers_below(&wide, &[GlobStep::AnyDepth], Some(tmp.path())),
            Some(Vec::new())
        );
        // A filesystem slower than the budget fails closed.
        let mut calls = 0;
        let mut slow = GlobBudget::with_clock(
            MAX_GLOB_TIME,
            Box::new(move || {
                calls += 1;
                MAX_GLOB_TIME * calls
            }),
        );
        assert_eq!(
            slow.markers_below(&narrow, &[GlobStep::AnyDepth], None),
            None
        );
    }

    /// The payload of a Bash call made from `cwd`.
    fn bash_call(cwd: &Path, command: &str) -> serde_json::Value {
        serde_json::json!({
            "session_id": "lookup",
            "cwd": cwd,
            "tool_name": "Bash",
            "tool_input": {"command": command},
            "tool_response": {"stdout": "x"}
        })
    }

    /// The disposition [`foreign_decision_within`] gives a call, `None` when no
    /// other marker governs it.
    fn foreign_disposition(
        cwd: &Path,
        command: &str,
        own_marker: Option<&Path>,
        home: Option<&Path>,
        budget: impl FnOnce() -> GlobBudget,
    ) -> Option<CaptureDisposition> {
        let raw = bash_call(cwd, command);
        foreign_decision_within(
            AgentKind::ClaudeCode,
            &raw,
            &lexical_capture_cwd(&cwd.to_string_lossy()),
            own_marker,
            home,
            budget,
        )
        .map(|decision| decision.protocol().disposition())
    }

    /// Regression (#1977): a shell does not expand a `(` or `{` inside
    /// quotes, so a quoted one next to a `/` (an awk block, a jq group) is
    /// text and the call keeps its output with no marker anywhere.
    /// Adversarial: an unquoted brace expansion or zsh group that spans a
    /// separator still proves nothing, and quoted braces that list
    /// alternatives, which a program that globs its own argument expands,
    /// are followed into the sibling checkout they name.
    #[test]
    fn a_quoted_group_or_brace_next_to_a_separator_is_text() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let plain = work.join("plain");
        let a = work.join("a");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(a.join(".git")).unwrap();
        std::fs::write(
            a.join(".ai-memory.toml"),
            "[capture]\nignore_paths = [\"secrets.env\"]\n",
        )
        .unwrap();
        let fast = || GlobBudget::with_clock(MAX_GLOB_TIME, Box::new(|| Duration::ZERO));
        for command in [
            "echo '(a/b)'",
            "echo 'a/(b'",
            "echo 'a/{b'",
            "echo \"(a/b)\"",
            "echo a/\\(b",
            "awk '{print $1/2}' f.txt",
            "jq '(.a // \"x\")' f.json",
            "jq '{a: .x, b: (.y/2)}' f.json",
            "bash -c \"awk '{print \\$1/2}' f.txt\"",
        ] {
            assert_eq!(
                foreign_disposition(&plain, command, None, None, fast),
                None,
                "{command}"
            );
        }
        for command in ["cat {x/y,z}", "cat x/{y", "bash -c 'cat {x/y,z}'"] {
            assert_eq!(
                foreign_disposition(&plain, command, None, None, fast),
                Some(CaptureDisposition::MetadataOnly),
                "{command}"
            );
        }
        assert!(
            foreign_disposition(&plain, "rg -g '{../a/secrets.env,x}' key", None, None, fast)
                .is_some(),
            "the sibling checkout's marker governs a quoted alternative naming it"
        );
        assert_eq!(
            foreign_disposition(&plain, "rg -g '{../plain/x,y}' key", None, None, fast),
            None
        );
    }

    /// Regression (the docs promised it; v2.6.3 kept the call): a `**` that
    /// starts above the event's checkout skips the checkout's own subtree, so
    /// a checkout with more directories than the walk's bound keeps
    /// `ls ../**/README.md`. Adversarial: the sibling checkout's policy still
    /// drops `cat ../**/secrets.env`.
    #[test]
    fn a_globstar_above_the_checkout_skips_the_own_subtree() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let own = work.join("own");
        let a = work.join("a");
        std::fs::create_dir_all(own.join(".git")).unwrap();
        for index in 0..300 {
            std::fs::create_dir_all(own.join(format!("d{index}"))).unwrap();
        }
        const _: () = assert!(300 > MAX_GLOB_DIRECTORIES);
        std::fs::create_dir_all(&a).unwrap();
        let fast = || GlobBudget::with_clock(MAX_GLOB_TIME, Box::new(|| Duration::ZERO));
        assert_eq!(
            fast().markers_below(&work, &[GlobStep::AnyDepth], Some(&own)),
            Some(Vec::new())
        );
        assert_eq!(
            fast().markers_below(&work, &[GlobStep::AnyDepth], None),
            None,
            "without the skip the own subtree exceeds the bound"
        );
        assert_eq!(
            foreign_disposition(&own, "ls ../**/README.md", None, None, fast),
            None
        );
        std::fs::write(
            a.join(".ai-memory.toml"),
            "[capture]\nignore_paths = [\"secrets.env\"]\n",
        )
        .unwrap();
        assert_eq!(
            foreign_disposition(&own, "cat ../**/secrets.env", None, None, fast),
            Some(CaptureDisposition::Drop)
        );
    }

    /// Regression (v2.6.3 answered in milliseconds): many paths inside a deep
    /// tree look each directory's marker up once, not once per path and
    /// level, and the lookup shares the walk's budget. Running out of it
    /// inside the own checkout keeps the call (the own policy governs there);
    /// outside it the call is unprovable. Adversarial: a location outside
    /// the checkout is looked up first, so a long list inside it cannot spend
    /// the budget before another checkout's policy is found, and inside it a
    /// shallow nested marker is found before a deep list.
    #[test]
    fn marker_lookups_in_a_deep_tree_cost_one_probe_per_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let own = work.join("own");
        let a = work.join("a");
        let depth = 300;
        let deep = (0..depth).fold(own.clone(), |dir, _| dir.join("d"));
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir_all(own.join(".git")).unwrap();
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(
            a.join(".ai-memory.toml"),
            "[capture]\nignore_paths = [\"secrets.env\"]\n",
        )
        .unwrap();
        let spread: Vec<String> = (1..=depth)
            .map(|level| format!("{}f", "d/".repeat(level)))
            .collect();
        let inside = format!("cat {}", spread.join(" "));
        // A clock that counts its readings: one per probe or listing.
        let counted = |readings: std::rc::Rc<std::cell::Cell<usize>>, expire_after: usize| {
            move || {
                GlobBudget::with_clock(
                    MAX_GLOB_TIME,
                    Box::new(move || {
                        readings.set(readings.get() + 1);
                        if readings.get() > expire_after {
                            MAX_GLOB_TIME * 2
                        } else {
                            Duration::ZERO
                        }
                    }),
                )
            }
        };
        let readings = std::rc::Rc::new(std::cell::Cell::new(0));
        assert_eq!(
            foreign_disposition(
                &own,
                &inside,
                None,
                None,
                counted(readings.clone(), usize::MAX)
            ),
            None
        );
        assert!(
            readings.get() < 5 * depth,
            "{} probes for {depth} levels",
            readings.get()
        );
        // Out of budget inside the own checkout: kept.
        let readings = std::rc::Rc::new(std::cell::Cell::new(0));
        assert_eq!(
            foreign_disposition(&own, &inside, None, None, counted(readings, 10)),
            None
        );
        // Out of budget outside it: unprovable.
        let outside = (0..depth).fold(work.join("elsewhere"), |dir, _| dir.join("d"));
        std::fs::create_dir_all(&outside).unwrap();
        let readings = std::rc::Rc::new(std::cell::Cell::new(0));
        assert_eq!(
            foreign_disposition(
                &own,
                &format!("cat {}/f", outside.display()),
                None,
                None,
                counted(readings, 10)
            ),
            Some(CaptureDisposition::MetadataOnly)
        );
        // The other checkout's location comes first, whatever the order.
        let attack = format!("{inside} ../a/secrets.env");
        let readings = std::rc::Rc::new(std::cell::Cell::new(0));
        assert_eq!(
            foreign_disposition(&own, &attack, None, None, counted(readings, 10)),
            Some(CaptureDisposition::Drop)
        );
        // Inside the checkout the shallowest locations come first, so a
        // marker nested near the top is found before a deep list spends the
        // budget.
        std::fs::create_dir_all(own.join("vendor")).unwrap();
        std::fs::write(
            own.join("vendor").join(".ai-memory.toml"),
            "[capture]\nignore_paths = [\"secrets.env\"]\n",
        )
        .unwrap();
        let nested = format!("{inside} vendor/secrets.env");
        let readings = std::rc::Rc::new(std::cell::Cell::new(0));
        assert_eq!(
            foreign_disposition(&own, &nested, None, None, counted(readings, 10)),
            Some(CaptureDisposition::Drop)
        );
    }

    /// Adversarial: a `.git` at the home directory (a dotfiles repository)
    /// does not make every checkout under home the event's own, so a glob
    /// from `~/Projects` into a sibling checkout is still walked and that
    /// checkout's policy drops the call. Control: a harmless glob is kept.
    #[test]
    fn a_dotfiles_checkout_at_home_is_not_the_own_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let projects = home.join("Projects");
        let a = projects.join("a");
        std::fs::create_dir_all(home.join(".git")).unwrap();
        std::fs::create_dir_all(projects.join("b")).unwrap();
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(
            a.join(".ai-memory.toml"),
            "[capture]\nignore_paths = [\"secrets.env\"]\n",
        )
        .unwrap();
        let fast = || GlobBudget::with_clock(MAX_GLOB_TIME, Box::new(|| Duration::ZERO));
        for command in [
            "cat */secrets.env".to_owned(),
            format!("cat {}/*/secrets.env", projects.display()),
        ] {
            assert_eq!(
                foreign_disposition(&projects, &command, None, Some(&home), fast),
                Some(CaptureDisposition::Drop),
                "{command}"
            );
        }
        assert_eq!(
            foreign_disposition(&projects, "cat */README.md", None, Some(&home), fast),
            Some(CaptureDisposition::Keep)
        );
        assert!(!own_checkout(&home, Some(&home)));
        assert!(!own_checkout(tmp.path(), Some(&home)));
        assert!(!own_checkout(Path::new("/"), None));
        assert!(own_checkout(&a, Some(&home)));
    }

    /// Adversarial: syntax that builds a step out of the event's checkout
    /// reaches checkout A's policy: a `..` after a `**` (which can match no
    /// directory), a brace that builds `..`, a zsh glob group, an ANSI-C
    /// numeric escape, an indented patch header, and a Hermes `file_glob`.
    /// Controls: the same shapes that stay inside the checkout are kept.
    #[tokio::test]
    async fn constructed_parent_steps_answer_to_another_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let a = work.join("a");
        let b = work.join("b");
        for dir in [&a, &b.join(".git"), &b.join("sub").join("x")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(
            a.join(".ai-memory.toml"),
            "project = \"a\"\n[capture]\nignore_paths = [\"secrets.env\"]\n",
        )
        .unwrap();
        let event = |tool: &str, input: serde_json::Value| {
            serde_json::json!({
                "session_id": "constructed",
                "cwd": b,
                "tool_name": tool,
                "tool_input": input,
                "tool_response": {"stdout": "SENTINEL_MUST_NOT_BE_SPOOLED"}
            })
        };
        let bash = |command: &str| event("Bash", serde_json::json!({"command": command}));
        let attacks = [
            (
                "globstar parent",
                "claude-code",
                bash("cat ./**/../a/secrets.env"),
            ),
            (
                "globstar parent glob tool",
                "claude-code",
                event(
                    "Glob",
                    serde_json::json!({"pattern": "./**/../a/secrets.env"}),
                ),
            ),
            (
                "globstar parent grep filter",
                "claude-code",
                event(
                    "Grep",
                    serde_json::json!({"pattern": "KEY", "glob": "**/../a/secrets.env"}),
                ),
            ),
            ("brace dot", "claude-code", bash("cat .{.,x}/a/secrets.env")),
            (
                "brace empty",
                "claude-code",
                bash("cat {.,}./a/secrets.env"),
            ),
            (
                "brace twice",
                "claude-code",
                bash("cat .{.,.}/a/secrets.env"),
            ),
            (
                "brace sequence",
                "claude-code",
                bash("cat .{-..0}/a/secrets.env"),
            ),
            ("zsh group", "claude-code", bash("cat ../(a)/secrets.env")),
            (
                "zsh alternation",
                "claude-code",
                bash("cat ../(a|c)/secrets.env"),
            ),
            (
                "ansi-c hex",
                "claude-code",
                bash("cat ..$'\\x2f'a/secrets.env"),
            ),
            (
                "ansi-c octal",
                "claude-code",
                bash("cat $'\\056\\056'/a/secrets.env"),
            ),
            ("dot star", "claude-code", bash("cat .*/a/secrets.env")),
            (
                "dot question",
                "claude-code",
                bash("cat ./.?/a/secrets.env"),
            ),
            (
                "indented patch header",
                "codex",
                event(
                    "apply_patch",
                    serde_json::json!({"command": "*** Begin Patch\n*** Add File: sub/y.rs\n+y\n  *** Update File: ../a/secrets.env\n+KEY\n*** End Patch"}),
                ),
            ),
            (
                "hermes file glob",
                "hermes",
                event(
                    "search_files",
                    serde_json::json!({"pattern": "KEY", "path": "..", "file_glob": "a/*.env"}),
                ),
            ),
            (
                "ansi-c in a double-quoted script",
                "claude-code",
                bash("bash -c \"cat \\$'\\\\x2e\\\\x2e'/a/secrets.env\""),
            ),
            (
                "ansi-c in a double-quoted eval",
                "claude-code",
                bash("eval \"cat \\$'\\\\x2e\\\\x2e'/a/secrets.env\""),
            ),
            (
                "posix class dot glob",
                "claude-code",
                bash("cat .[[:punct:]]/a/secrets.env"),
            ),
            ("extglob at", "claude-code", bash("cat .@(.)/a/secrets.env")),
            (
                "extglob optional",
                "claude-code",
                bash("cat .?(.)/a/secrets.env"),
            ),
            (
                "extglob star",
                "claude-code",
                bash("cat .*(.)/a/secrets.env"),
            ),
            (
                "extglob plus",
                "claude-code",
                bash("cat .+(.)/a/secrets.env"),
            ),
            (
                "brace dot glob",
                "claude-code",
                bash("cat .{*,x}/a/secrets.env"),
            ),
            (
                "oversized brace sequence",
                "claude-code",
                bash("cat .{-..~}/a/secrets.env"),
            ),
        ];
        for (name, agent, raw) in attacks {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            let entries = spool_one(&data_dir, agent, None, &raw).await;
            assert!(
                entries
                    .iter()
                    .all(|entry| !entry.body.contains("SENTINEL_MUST_NOT_BE_SPOOLED")),
                "{name}: {entries:?}"
            );
        }
        let controls = [
            (
                "own globstar parent",
                "claude-code",
                bash("cat sub/**/../README.md"),
            ),
            ("own brace", "claude-code", bash("cat {sub,lib}/README.md")),
            ("own sequence", "claude-code", bash("cat v{1..3}/README.md")),
            ("subshell", "claude-code", bash("(cd sub && ls)")),
            ("dot list", "claude-code", bash("ls .*")),
            ("dot directory", "claude-code", bash("cat .config/x")),
            ("dot glob", "claude-code", bash("cat .github/*.yml")),
            (
                "ansi-c own",
                "claude-code",
                bash("cat sub$'\\x2f'x/README.md"),
            ),
            (
                "indented own patch",
                "codex",
                event(
                    "apply_patch",
                    serde_json::json!({"command": "*** Begin Patch\n  *** Add File: sub/x.rs\n+fn x() {}\n*** End Patch"}),
                ),
            ),
            (
                "hermes own file glob",
                "hermes",
                event(
                    "search_files",
                    serde_json::json!({"pattern": "KEY", "path": "sub", "file_glob": "x/*.rs"}),
                ),
            ),
            (
                "double-quoted script",
                "claude-code",
                bash("bash -c \"echo \\$HOME && cat ../a/README.md\""),
            ),
            ("posix class own", "claude-code", bash("ls .[[:alpha:]]*")),
            (
                "posix class own directory",
                "claude-code",
                bash("cat .[[:alpha:]]x/README.md"),
            ),
            // Regression (v2.6.3 kept these): an expansion too large to list
            // that cannot leave the checkout.
            (
                "oversized brace",
                "claude-code",
                bash("touch test/file{1..200}.txt"),
            ),
            (
                "oversized directory brace",
                "claude-code",
                bash("mkdir -p build/{1..100}/out"),
            ),
            (
                "oversized dotted brace",
                "claude-code",
                bash("rm -f logs/app.{1..99}.log"),
            ),
            (
                "oversized product",
                "claude-code",
                bash("cat data/{a..h}{1..9}.csv"),
            ),
        ];
        for (name, agent, raw) in controls {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            let entries = spool_one(&data_dir, agent, None, &raw).await;
            assert_eq!(entries.len(), 1, "{name}");
            assert!(
                entries[0].body.contains("SENTINEL_MUST_NOT_BE_SPOOLED"),
                "{name}: {}",
                entries[0].body
            );
        }
    }

    /// Under the default `basename` strategy the server files two
    /// subdirectories of one unmarked repository under two projects, so an
    /// import from one must not take the other's events. The same directory
    /// still agrees, a subdirectory joins a project rooted at the repository
    /// root, and a `repo-root` marker keeps the whole repository together.
    #[test]
    fn subdirectories_of_one_repository_are_one_project_only_under_repo_root() {
        let tmp = tempfile::tempdir().unwrap();
        let (basename, repo_root) = (tmp.path().join("rr"), tmp.path().join("rt"));
        for repo in [&basename, &repo_root] {
            for sub in ["sub1", "sub2"] {
                std::fs::create_dir_all(repo.join(sub)).unwrap();
            }
            let init = std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(repo)
                .status()
                .unwrap();
            assert!(init.success());
        }
        std::fs::write(
            repo_root.join(".ai-memory.toml"),
            "project_strategy = \"repo-root\"\n",
        )
        .unwrap();
        let path = |dir: &Path| dir.to_string_lossy().into_owned();
        // An empty home keeps a developer's own `~/.ai-memory.toml` (which
        // applies to every cwd) out of the routing decision.
        let home = tempfile::tempdir().unwrap();
        let routes_to_same_project = |source: &str, destination: &str| {
            routes_to_same_project_with(source, destination, |cwd| {
                crate::commands::hook_capture::hook_scope_with_home(cwd, None, Some(home.path()))
            })
        };
        assert!(!routes_to_same_project(
            &path(&basename.join("sub1")),
            &path(&basename.join("sub2"))
        ));
        assert!(!routes_to_same_project(
            &path(&basename.join("sub1")),
            &path(&basename)
        ));
        assert!(routes_to_same_project(
            &path(&basename),
            &path(&basename.join("sub1"))
        ));
        assert!(routes_to_same_project(
            &path(&basename.join("sub1")),
            &path(&basename.join("sub1").join("."))
        ));
        assert!(routes_to_same_project(
            &path(&repo_root.join("sub1")),
            &path(&repo_root.join("sub2"))
        ));
    }

    #[tokio::test]
    async fn shell_command_reading_an_ignored_path_is_dropped_before_spool() {
        for (command, spooled) in [("cat ./secret/*.md | head", 0), ("cat public/readme.md", 1)] {
            for event in ["pre-tool-use", "post-tool-use"] {
                let tmp = tempfile::tempdir().unwrap();
                std::fs::write(
                    tmp.path().join(".ai-memory.toml"),
                    "[capture]\nignore_paths = [\"secret/**\"]\n",
                )
                .unwrap();
                let data_dir = tmp.path().join("data");
                let mut args = devin_hook_args(event);
                args.agent = "claude-code".into();
                let raw = serde_json::json!({
                    "session_id": "shell", "cwd": tmp.path(),
                    "tool_name": "Bash", "tool_input": {"command": command},
                    "tool_response": {"stdout": "SENTINEL_CONTENT"},
                });
                let mut stdout = Vec::new();
                run_with_payload(
                    Some(data_dir.clone()),
                    args,
                    raw.to_string(),
                    &mut stdout,
                    |_, _| panic!("tool events below the threshold must only spool"),
                )
                .await
                .unwrap();
                assert_eq!(
                    hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)),
                    spooled,
                    "{event}: {command}"
                );
            }
        }
    }

    /// Gemini CLI's `run_shell_command` and `read_many_files` were unknown
    /// tools, so the native hook spooled their raw output even when they read
    /// an ignored path. Both events of each call are now dropped before the
    /// spool; public calls are still spooled with their family recorded.
    #[tokio::test]
    async fn gemini_cli_shell_and_read_many_files_exclusions_drop_before_spool() {
        let cases = [
            (
                "run_shell_command",
                serde_json::json!({"command": "cat secret/token.txt"}),
                0,
            ),
            (
                "run_shell_command",
                serde_json::json!({"command": "cat token.txt", "dir_path": "secret"}),
                0,
            ),
            (
                "read_many_files",
                serde_json::json!({"include": ["secret/token.txt"]}),
                0,
            ),
            (
                "read_many_files",
                serde_json::json!({"include": ["README.md", "secret/token.txt"]}),
                0,
            ),
            (
                "read_many_files",
                serde_json::json!({"include": ["**/*.txt"]}),
                0,
            ),
            (
                "run_shell_command",
                serde_json::json!({"command": "cat README.md"}),
                1,
            ),
            (
                "read_many_files",
                serde_json::json!({"include": ["README.md", "src/**/*.rs"]}),
                1,
            ),
        ];
        for (tool, input, spooled) in cases {
            for event in ["pre-tool-use", "post-tool-use"] {
                let tmp = tempfile::tempdir().unwrap();
                std::fs::write(
                    tmp.path().join(".ai-memory.toml"),
                    "[capture]\nignore_paths = [\"secret/**\"]\n",
                )
                .unwrap();
                let data_dir = tmp.path().join("data");
                let mut args = devin_hook_args(event);
                args.agent = "gemini-cli".into();
                let raw = serde_json::json!({
                    "session_id": "gemini", "cwd": tmp.path(),
                    "tool_name": tool, "tool_input": input,
                    "tool_response": {"llmContent": "SENTINEL_CONTENT"},
                });
                run_with_payload(
                    Some(data_dir.clone()),
                    args,
                    raw.to_string(),
                    &mut Vec::new(),
                    |_, _| panic!("tool events below the threshold must only spool"),
                )
                .await
                .unwrap();
                let spool = hook_spool::spool_dir(&data_dir);
                let entries = if spool.exists() {
                    read_spooled_entries(&spool)
                } else {
                    Vec::new()
                };
                assert_eq!(entries.len(), spooled, "{event}: {tool} {input}");
                for entry in &entries {
                    let body: serde_json::Value = serde_json::from_str(&entry.body).unwrap();
                    let family = if tool == "read_many_files" {
                        "file"
                    } else {
                        "non-file"
                    };
                    assert_eq!(
                        body["_ai_memory_capture"]["tool_family"], family,
                        "{event}: {tool}"
                    );
                    assert_eq!(
                        body["_ai_memory_capture"]["disposition"], "keep",
                        "{event}: {tool}"
                    );
                }
            }
        }
    }

    /// Calls that used to carry an excluded file's content into the spool: a
    /// Gemini `read_many_files` directory entry (read as `entry/**`), Copilot
    /// CLI's runtime `view`/`create`, tools reading back an earlier command's
    /// output, and a shell word with brace expansion or a bracket class. Each
    /// attempt is dropped or stripped to metadata before the spool; the
    /// public controls still spool with their content.
    #[tokio::test]
    async fn excluded_content_cannot_reach_the_spool_through_unevaluated_tool_shapes() {
        let cases = [
            (
                "gemini-cli",
                "read_many_files",
                serde_json::json!({"include": ["docs"]}),
                None,
            ),
            (
                "gemini-cli",
                "read_many_files",
                serde_json::json!({"include": ["."]}),
                None,
            ),
            (
                "gemini-cli",
                "read_many_files",
                serde_json::json!({"include": ["src"]}),
                Some("keep"),
            ),
            (
                "copilot-cli",
                "view",
                serde_json::json!({"path": "docs/adr/0001.md"}),
                None,
            ),
            (
                "copilot-cli",
                "create",
                serde_json::json!({"path": "docs/adr/0002.md", "file_text": "x"}),
                None,
            ),
            (
                "copilot-cli",
                "view",
                serde_json::json!({"path": "src/lib.rs"}),
                Some("keep"),
            ),
            (
                "copilot-cli",
                "read_bash",
                serde_json::json!({"shellId": "s1"}),
                Some("metadata-only"),
            ),
            (
                "claude-code",
                "BashOutput",
                serde_json::json!({"bash_id": "b1"}),
                Some("metadata-only"),
            ),
            (
                "claude-code",
                "TaskOutput",
                serde_json::json!({"task_id": "b1"}),
                Some("metadata-only"),
            ),
            (
                "claude-code",
                "Bash",
                serde_json::json!({"command": "cat docs/{adr,x}/0001.md"}),
                Some("metadata-only"),
            ),
            (
                "claude-code",
                "Bash",
                serde_json::json!({"command": "cat docs/ad[r]/0001.md"}),
                Some("metadata-only"),
            ),
            (
                "claude-code",
                "Bash",
                serde_json::json!({"command": "cat 'docs/{adr,x}/0001.md'"}),
                Some("keep"),
            ),
        ];
        for (agent, tool, input, expected) in cases {
            let tmp = tempfile::tempdir().unwrap();
            std::fs::write(
                tmp.path().join(".ai-memory.toml"),
                "[capture]\nignore_paths = [\"docs/adr/**\"]\n",
            )
            .unwrap();
            let data_dir = tmp.path().join("data");
            let raw = serde_json::json!({
                "session_id": "gaps", "cwd": tmp.path(),
                "tool_name": tool, "tool_input": input,
                "tool_response": {"content": "SENTINEL_CONTENT"},
                "tool_result": {"result_type": "success", "text_result_for_llm": "SENTINEL_CONTENT"},
            });
            let entries = spool_one(&data_dir, agent, None, &raw).await;
            let label = format!("{agent} {tool} {input}");
            match expected {
                None => assert!(entries.is_empty(), "{label}: must not spool"),
                Some(disposition) => {
                    assert_eq!(entries.len(), 1, "{label}");
                    let body: serde_json::Value = serde_json::from_str(&entries[0].body).unwrap();
                    assert_eq!(
                        body["_ai_memory_capture"]["disposition"], disposition,
                        "{label}"
                    );
                    assert_eq!(
                        entries[0].body.contains("SENTINEL_CONTENT"),
                        disposition == "keep",
                        "{label}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn codex_native_capture_policy_runs_before_spool_and_preserves_identity() {
        for (tool, input, disposition) in [
            (
                "read_file",
                serde_json::json!({"path": "secret/private.txt"}),
                CaptureDisposition::Drop,
            ),
            (
                "apply_patch",
                serde_json::json!({"command": "*** Begin Patch\n*** Add File: secret/private.txt\n+PRIVATE_CONTENT\n*** End Patch"}),
                CaptureDisposition::MetadataOnly,
            ),
            (
                "apply_patch",
                serde_json::json!(null),
                CaptureDisposition::MetadataOnly,
            ),
        ] {
            for event in ["pre-tool-use", "post-tool-use"] {
                let tmp = tempfile::tempdir().unwrap();
                std::fs::write(
                    tmp.path().join(".ai-memory.toml"),
                    "workspace = \"native\"\nproject = \"codex\"\n[capture]\nignore_paths = [\"secret/**\"]\n",
                ).unwrap();
                let data_dir = tmp.path().join("data");
                let mut args = devin_hook_args(event);
                args.agent = "codex".into();
                let raw = serde_json::json!({
                    "session_id": "native-codex", "cwd": tmp.path(), "turn_id": "turn-1",
                    "hook_event_name": if event == "pre-tool-use" { "PreToolUse" } else { "PostToolUse" },
                    "tool_name": tool, "tool_input": input, "tool_use_id": "call-native-1",
                    "tool_response": {"content": [{"type": "text", "text": "PRIVATE_CONTENT"}]},
                });
                let mut stdout = Vec::new();
                run_with_payload(
                    Some(data_dir.clone()),
                    args,
                    raw.to_string(),
                    &mut stdout,
                    |_, _| {
                        panic!("tool events below the threshold must only spool");
                    },
                )
                .await
                .unwrap();
                assert_eq!(stdout, b"{}\n");
                let spool = hook_spool::spool_dir(&data_dir);
                if disposition == CaptureDisposition::Drop {
                    assert!(!spool.exists());
                } else {
                    let entries = read_spooled_entries(&spool);
                    assert_eq!(entries.len(), 1);
                    let entry = &entries[0];
                    assert_eq!(query_param(&entry.url, "agent"), Some("codex"));
                    assert_eq!(query_param(&entry.url, "workspace"), Some("native"));
                    assert_eq!(query_param(&entry.url, "project"), Some("codex"));
                    assert!(query_param(&entry.url, "ingest_key").is_some());
                    assert!(!entry.body.contains("PRIVATE_CONTENT"));
                    assert!(!entry.body.contains("private.txt"));
                    let body: serde_json::Value = serde_json::from_str(&entry.body).unwrap();
                    assert_eq!(body["session_id"], "native-codex");
                    assert_eq!(body["tool_call_id"], "call-native-1");
                    assert_eq!(body["_ai_memory_capture"]["disposition"], "metadata-only");
                    assert_eq!(
                        body["_ai_memory_capture"]["extraction_state"],
                        "missing-or-malformed"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn repeated_native_tool_callbacks_spool_the_same_ingest_key() {
        for agent in ["codex", "claude-code"] {
            let tmp = tempfile::tempdir().unwrap();
            let data_dir = tmp.path().join("data");
            let raw = serde_json::json!({
                "session_id": "a56fec84-ca7c-40c3-9295-100f919fea15",
                "cwd": tmp.path(),
                "turn_id": "turn-1",
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": "pwd"},
                "tool_use_id": "call-1",
            });
            for _ in 0..2 {
                let mut args = devin_hook_args("post-tool-use");
                args.agent = agent.into();
                run_with_payload(
                    Some(data_dir.clone()),
                    args,
                    raw.to_string(),
                    &mut Vec::new(),
                    |_, _| panic!("tool callbacks below the threshold must only spool"),
                )
                .await
                .unwrap();
            }
            let entries = read_spooled_entries(&hook_spool::spool_dir(&data_dir));
            assert_eq!(entries.len(), 2);
            let key = |index: usize| query_param(&entries[index].url, "ingest_key").unwrap();
            assert_eq!(key(0), key(1), "replayed {agent} callback");
        }
    }

    #[test]
    fn native_tool_ingest_keys_keep_distinct_callback_coordinates() {
        let callback = serde_json::json!({
            "session_id": "a56fec84-ca7c-40c3-9295-100f919fea15",
            "hook_event_name": "PostToolUse",
            "turn_id": "turn-1",
            "tool_use_id": "call-1",
        });
        let codex_post =
            native_tool_ingest_key(AgentKind::Codex, HookEvent::PostToolUse, &callback).unwrap();
        assert_eq!(codex_post.len(), 64);
        assert!(codex_post.bytes().all(|byte| byte.is_ascii_hexdigit()));
        for (field, value) in [
            ("tool_use_id", "call-2"),
            ("turn_id", "turn-2"),
            ("session_id", "131e9784-ea4d-4217-becb-677742eefc75"),
            ("agent_id", "agent-1"),
        ] {
            let mut other = callback.clone();
            other[field] = serde_json::json!(value);
            assert_ne!(
                native_tool_ingest_key(AgentKind::Codex, HookEvent::PostToolUse, &other).unwrap(),
                codex_post,
                "changed {field}",
            );
        }
        let claude_post =
            native_tool_ingest_key(AgentKind::ClaudeCode, HookEvent::PostToolUse, &callback)
                .unwrap();
        assert_ne!(claude_post, codex_post);
        let mut failure = callback.clone();
        failure["hook_event_name"] = serde_json::json!("PostToolUseFailure");
        let claude_failure =
            native_tool_ingest_key(AgentKind::ClaudeCode, HookEvent::PostToolUse, &failure)
                .unwrap();
        assert_ne!(claude_failure, claude_post);

        let mut pre = callback;
        pre["hook_event_name"] = serde_json::json!("PreToolUse");
        let codex_pre =
            native_tool_ingest_key(AgentKind::Codex, HookEvent::PreToolUse, &pre).unwrap();
        assert_ne!(codex_pre, codex_post);
    }

    #[test]
    fn native_tool_ingest_key_requires_the_native_callback_identity() {
        let complete = serde_json::json!({
            "session_id": "a56fec84-ca7c-40c3-9295-100f919fea15",
            "hook_event_name": "PostToolUse",
            "turn_id": "turn-1",
            "tool_use_id": "call-1",
        });
        for name in ["session_id", "hook_event_name", "turn_id", "tool_use_id"] {
            let mut partial = complete.clone();
            partial.as_object_mut().unwrap().remove(name);
            assert!(
                native_tool_ingest_key(AgentKind::Codex, HookEvent::PostToolUse, &partial)
                    .is_none(),
                "absent {name}",
            );
        }
        assert!(
            native_tool_ingest_key(AgentKind::ClaudeDesktop, HookEvent::PostToolUse, &complete)
                .is_none()
        );
        assert!(native_tool_ingest_key(AgentKind::Codex, HookEvent::Stop, &complete).is_none());
    }

    #[tokio::test]
    async fn hermes_file_exclusion_drops_before_spool_or_drain() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".ai-memory.toml"),
            "[capture]\nignore_paths = [\"secret/**\"]\n",
        )
        .unwrap();
        let data_dir = tmp.path().join("data");
        let mut stdout = Vec::new();
        let called = std::cell::Cell::new(false);
        let mut args = devin_hook_args("post-tool-use");
        args.agent = "hermes".into();
        let raw = serde_json::json!({
            "hook_event_name": "post_tool_call",
            "tool_name": "write_file",
            "tool_input": {
                "path": "secret/token.txt",
                "content": "SENTINEL_MUST_NOT_BE_SPOOLED"
            },
            "session_id": "hermes-session",
            "cwd": tmp.path(),
            "extra": {"tool_call_id": "call-42", "status": "ok"}
        });
        run_with_payload_in_home(
            Some(data_dir.clone()),
            args,
            raw.to_string(),
            &mut stdout,
            |_, _| {
                called.set(true);
                Ok(())
            },
            home_dir(),
            RuntimeEnv::default(),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        assert!(!called.get());
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)), 0);
    }

    #[tokio::test]
    async fn pool_file_exclusion_drops_before_spool_or_drain() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".ai-memory.toml"),
            "[capture]\nignore_paths = [\"secret/**\"]\n",
        )
        .unwrap();
        let data_dir = tmp.path().join("data");
        let mut stdout = Vec::new();
        let called = std::cell::Cell::new(false);
        let mut args = devin_hook_args("post-tool-use");
        args.agent = "pool".into();
        let raw = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "write",
            "tool_input": {
                "path": "secret/token.txt",
                "content": "SENTINEL_MUST_NOT_BE_SPOOLED"
            },
            "session_id": "pool-session",
            "cwd": tmp.path()
        });
        run_with_payload(
            Some(data_dir.clone()),
            args,
            raw.to_string(),
            &mut stdout,
            |_, _| {
                called.set(true);
                Ok(())
            },
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        assert!(!called.get());
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn capture_drop_handles_symlinked_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(
            project.join(".ai-memory.toml"),
            "[capture]\nignore_paths = [\"secret/**\"]\n",
        )
        .unwrap();
        let alias = tmp.path().join("project-alias");
        std::os::unix::fs::symlink(&project, &alias).unwrap();

        let data_dir = tmp.path().join("data");
        let mut stdout = Vec::new();
        let called = std::cell::Cell::new(false);
        run_with_payload(
            Some(data_dir.clone()),
            devin_hook_args("post-tool-use"),
            serde_json::json!({
                "cwd": alias,
                "tool_name": "Edit",
                "tool_input": {"path": "secret/SENTINEL"}
            })
            .to_string(),
            &mut stdout,
            |_, _| {
                called.set(true);
                Ok(())
            },
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        assert!(!called.get());
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)), 0);
    }

    #[tokio::test]
    async fn invalid_capture_marker_spools_only_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".ai-memory.toml"),
            "[capture]\nunknown = 1\n",
        )
        .unwrap();
        let data_dir = tmp.path().join("data");
        let mut stdout = Vec::new();
        run_with_payload(Some(data_dir.clone()), devin_hook_args("post-tool-use"), serde_json::json!({"cwd":tmp.path(),"tool_name":"Edit","tool_input":{"path":"SENTINEL_PATH","args":"SENTINEL_ARGS"},"output":"SENTINEL_OUTPUT","error":"SENTINEL_ERROR","nested":{"raw":"SENTINEL_NESTED"}}).to_string(), &mut stdout, |_, _| Ok(())).await.unwrap();
        let entry = read_spooled_entries(&hook_spool::spool_dir(&data_dir))
            .pop()
            .unwrap();
        for sentinel in [
            "SENTINEL_PATH",
            "SENTINEL_ARGS",
            "SENTINEL_OUTPUT",
            "SENTINEL_ERROR",
            "SENTINEL_NESTED",
        ] {
            assert!(!entry.body.contains(sentinel));
        }
        assert!(entry.body.contains("_ai_memory_capture"));
    }

    #[tokio::test]
    async fn check_capture_has_no_spool_side_effects() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let mut args = devin_hook_args("post-tool-use");
        args.check_capture = true;
        let mut stdout = Vec::new();
        run_with_payload(Some(data_dir.clone()), args, serde_json::json!({"cwd":tmp.path(),"tool_name":"Edit","tool_input":{"path":"SENTINEL"}}).to_string(), &mut stdout, |_, _| Err(std::io::Error::other("must not spawn"))).await.unwrap();
        let output: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
        // Pin the exact key set, not just its size: `--check-capture` is how an
        // operator verifies an opt-out, so a field silently appearing or
        // vanishing here is a defect in its own right.
        let mut keys: Vec<&str> = output
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "admits_capture",
                "capture_mode",
                "disposition",
                "event_admits_capture",
                "extraction_state",
                "marker_present",
                "path_count",
                "policy_admits_capture",
                "policy_state",
                "scope",
                "scope_resolution",
                "server_profile",
                "server_resolution",
                "tool_family",
                "version",
            ]
        );
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)), 0);
        assert!(!String::from_utf8(stdout).unwrap().contains("SENTINEL"));
    }

    #[tokio::test]
    async fn check_capture_refuses_partial_scope_and_excluded_content() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let marker = tmp.path().join(".ai-memory.toml");
        for (declaration, path, admits, resolution) in [
            ("workspace = \"team\"\n", "public.txt", false, "partial"),
            (
                "workspace = \"team\"\nproject = \"app\"\n",
                "secret/token.txt",
                false,
                "explicit",
            ),
            (
                "workspace = \"team\"\nproject = \"app\"\n",
                "public.txt",
                true,
                "explicit",
            ),
        ] {
            std::fs::write(
                &marker,
                format!("{declaration}[capture]\nignore_paths = [\"secret/**\"]\n"),
            )
            .unwrap();
            let mut args = devin_hook_args("post-tool-use");
            args.check_capture = true;
            let mut stdout = Vec::new();
            run_with_payload(
                Some(data_dir.clone()), args,
                serde_json::json!({"cwd":tmp.path(), "tool_name":"Edit", "tool_input":{"path":path,"content":"PRIVATE_CONTENT_SENTINEL"}}).to_string(),
                &mut stdout,
                |_, _| Err(std::io::Error::other("inspection must not spawn")),
            ).await.unwrap();
            let report: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
            assert_eq!(report["policy_admits_capture"], admits, "{report}");
            assert_eq!(report["scope_resolution"], resolution);
            assert_eq!(report["scope"]["workspace"], "team");
            let printed = String::from_utf8(stdout).unwrap();
            assert!(!printed.contains("PRIVATE_CONTENT_SENTINEL"));
            assert!(!printed.contains("token.txt"));
            assert!(!data_dir.exists());
        }
    }

    /// `--check-capture` is how an operator verifies what the native hook will
    /// do, so its report must agree with what the same payload actually leaves
    /// in the spool. Each marker variant runs through both paths with the same
    /// payload cwd and capture mode: the event reaches the spool exactly when
    /// `admits_capture` holds and the disposition is not `drop`, and a
    /// `metadata-only` report means the spooled body is metadata only.
    #[tokio::test]
    async fn check_capture_report_matches_the_native_spool_decision() {
        // The hook resolves markers against the live home, where a
        // contributor's own `~/.ai-memory.toml` applies to every cwd.
        if !ai_memory_test_support::running_with_empty_home() {
            return ai_memory_test_support::rerun_with_empty_home(concat!(
                module_path!(),
                "::check_capture_report_matches_the_native_spool_decision"
            ));
        }
        let tmp = tempfile::tempdir().unwrap();
        let allowlist = Some(crate::cli::CaptureModeArg::Allowlist);
        // (name, marker, tool path, admits_capture, policy_admits_capture,
        //  scope_resolution, disposition)
        for (name, marker, path, admits, policy_admits, resolution, disposition) in [
            (
                "project-only",
                Some("project = \"app\"\n"),
                "public.txt",
                true,
                false,
                "partial",
                "keep",
            ),
            (
                "workspace-only",
                Some("workspace = \"team\"\n"),
                "public.txt",
                true,
                false,
                "partial",
                "keep",
            ),
            (
                "both",
                Some("workspace = \"team\"\nproject = \"app\"\n"),
                "public.txt",
                true,
                true,
                "explicit",
                "keep",
            ),
            // Names outside the recommended lowercase convention are forwarded
            // as given; the hook does not judge them.
            (
                "unconventional-names",
                Some("workspace = \"../evil\"\nproject = \"Bad Name!\"\n"),
                "public.txt",
                true,
                true,
                "explicit",
                "keep",
            ),
            (
                "empty-project",
                Some("workspace = \"team\"\nproject = \"\"\n"),
                "public.txt",
                true,
                false,
                "partial",
                "keep",
            ),
            (
                "invalid-toml",
                Some("workspace = \"team\nproject = [\n"),
                "public.txt",
                true,
                true,
                "server-derived",
                "metadata-only",
            ),
            (
                "capture-exclusion",
                Some(
                    "workspace = \"team\"\nproject = \"app\"\n\
                     [capture]\nignore_paths = [\"secret/**\"]\n",
                ),
                "secret/token.txt",
                true,
                false,
                "explicit",
                "drop",
            ),
            (
                "no-marker",
                None,
                "public.txt",
                false,
                false,
                "server-derived",
                "keep",
            ),
        ] {
            let repo = tmp.path().join(name);
            std::fs::create_dir_all(&repo).unwrap();
            if let Some(marker) = marker {
                std::fs::write(repo.join(".ai-memory.toml"), marker).unwrap();
            }
            let raw = serde_json::json!({
                "cwd": repo,
                "tool_name": "Edit",
                "tool_input": {"path": path, "content": "PRIVATE_CONTENT_SENTINEL"}
            });

            let check_data = tmp.path().join(format!("check-{name}"));
            let mut args = devin_hook_args("post-tool-use");
            args.check_capture = true;
            args.capture_mode = allowlist;
            let mut stdout = Vec::new();
            run_with_payload(
                Some(check_data.clone()),
                args,
                raw.to_string(),
                &mut stdout,
                |_, _| Err(std::io::Error::other("inspection must not spawn")),
            )
            .await
            .unwrap();
            let report: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
            assert!(!check_data.exists(), "{name}: inspection wrote state");
            assert_eq!(report["admits_capture"], admits, "{name}: {report}");
            assert_eq!(
                report["policy_admits_capture"], policy_admits,
                "{name}: {report}"
            );
            assert_eq!(report["scope_resolution"], resolution, "{name}: {report}");
            assert_eq!(report["disposition"], disposition, "{name}: {report}");

            let entries = spool_one(
                &tmp.path().join(format!("spool-{name}")),
                "devin",
                allowlist,
                &raw,
            )
            .await;
            let reported_spool =
                report["admits_capture"] == true && report["disposition"] != "drop";
            assert_eq!(
                entries.len(),
                usize::from(reported_spool),
                "{name}: check-capture reported {report} but the native hook spooled {}",
                entries.len()
            );
            if let Some(entry) = entries.first() {
                let metadata_only = entry.body.contains("\"disposition\":\"metadata-only\"");
                assert_eq!(
                    metadata_only,
                    report["disposition"] == "metadata-only",
                    "{name}: {}",
                    entry.body
                );
                assert_eq!(
                    entry.body.contains("PRIVATE_CONTENT_SENTINEL"),
                    !metadata_only,
                    "{name}: {}",
                    entry.body
                );
            }
        }
    }

    #[tokio::test]
    async fn check_capture_bounds_marker_hints_and_refuses_oversized_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        for (workspace, identity, admits) in [
            ("x".repeat(513), "app".to_owned(), false),
            ("team".to_owned(), "y".repeat(513), false),
            ("team".to_owned(), "y".repeat(512), true),
        ] {
            std::fs::write(
                tmp.path().join(".ai-memory.toml"),
                format!(
                    "workspace = \"{workspace}\"\nproject = \"app\"\nidentity = \"{identity}\"\n"
                ),
            )
            .unwrap();
            let mut args = devin_hook_args("post-tool-use");
            args.check_capture = true;
            let mut stdout = Vec::new();
            run_with_payload(
                Some(data_dir.clone()), args,
                serde_json::json!({"cwd":tmp.path(), "tool_name":"Edit", "tool_input":{"path":"public.txt"}}).to_string(),
                &mut stdout,
                |_, _| Err(std::io::Error::other("inspection must not spawn")),
            ).await.unwrap();
            let report: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
            assert_eq!(report["policy_admits_capture"], admits, "{report}");
            assert_eq!(
                report["scope_resolution"],
                if admits { "explicit" } else { "unavailable" }
            );
            assert_eq!(report["scope"]["project"], "app");
            let printed = String::from_utf8(stdout).unwrap();
            for (field, value) in [("workspace", &workspace), ("identity", &identity)] {
                if value.len() > 512 {
                    assert!(report["scope"][field].is_null(), "{report}");
                    assert!(!printed.contains(value));
                } else {
                    assert_eq!(report["scope"][field], value.as_str());
                }
            }
            assert!(!data_dir.exists());
            // Inspection bounds do not change the native routing contract.
            let suffix = marker_query_suffix(tmp.path().to_str().unwrap(), None);
            assert!(suffix.contains(&workspace));
            assert!(suffix.contains(&format!("&identity={identity}")));
        }
    }

    #[tokio::test]
    async fn check_capture_reports_rejected_lifecycle_without_delivery() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let mut args = devin_hook_args("session-start");
        args.agent = "antigravity-cli".into();
        args.check_capture = true;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            args,
            serde_json::json!({"cwd":tmp.path(),"invocationNum":4}).to_string(),
            &mut stdout,
            |_, _| Err(std::io::Error::other("inspection must not spawn")),
        )
        .await
        .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(report["event_admits_capture"], false);
        assert_eq!(report["policy_admits_capture"], false);
        assert!(!data_dir.exists());
    }

    #[tokio::test]
    async fn inactive_appends_only_the_file_field_and_active_keep_adds_protocol() {
        let tmp = ai_memory_test_support::tempdir_outside_any_checkout();
        let inactive_data = tmp.path().join("inactive-data");
        let inactive_payload =
            serde_json::json!({"cwd":tmp.path(),"tool_name":"Edit","tool_input":{"path":"public"}})
                .to_string();
        let mut stdout = Vec::new();
        run_with_payload(
            Some(inactive_data.clone()),
            devin_hook_args("post-tool-use"),
            inactive_payload.clone(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        // A file-tool PostToolUse now carries the file path field (#1843),
        // appended; no claim is attached under an inactive policy and every
        // other byte is as the harness sent it.
        let expected = format!(
            r#"{},"_ai_memory_file":{{"version":1,"skipped":"no_checkout"}}}}"#,
            inactive_payload.strip_suffix('}').unwrap()
        );
        assert_eq!(
            read_spooled_entries(&hook_spool::spool_dir(&inactive_data))[0].body,
            expected
        );

        std::fs::write(
            tmp.path().join(".ai-memory.toml"),
            "[capture]\nignore_paths = [\"secret/**\"]\n",
        )
        .unwrap();
        let active_data = tmp.path().join("active-data");
        run_with_payload(
            Some(active_data.clone()),
            devin_hook_args("post-tool-use"),
            serde_json::json!({"cwd":tmp.path(),"tool_name":"Edit","tool_input":{"path":"public"}})
                .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        let body: serde_json::Value = serde_json::from_str(
            &read_spooled_entries(&hook_spool::spool_dir(&active_data))[0].body,
        )
        .unwrap();
        assert_eq!(body["_ai_memory_capture"]["disposition"], "keep");
        assert_eq!(body["_ai_memory_capture"]["policy_state"], "active");
    }

    /// Run one native hook event into its own data dir and return the spooled
    /// body, or `None` when nothing was spooled.
    async fn spooled_body(
        data: PathBuf,
        event: &str,
        agent: &str,
        payload: serde_json::Value,
    ) -> Option<serde_json::Value> {
        let mut args = devin_hook_args(event);
        args.agent = agent.into();
        run_with_payload(
            Some(data.clone()),
            args,
            payload.to_string(),
            &mut Vec::new(),
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        let spool = hook_spool::spool_dir(&data);
        if !spool.exists() {
            return None;
        }
        read_spooled_entries(&spool)
            .first()
            .map(|entry| serde_json::from_str(&entry.body).unwrap())
    }

    /// #1843: a kept file-tool PostToolUse carries `_ai_memory_file` with the
    /// one file's checkout-relative path, under an inactive or an active
    /// policy, or why it has none. A PreToolUse, a two-file patch and a
    /// metadata-only event carry no field, and an ignored path is not sent.
    #[tokio::test]
    async fn post_tool_use_carries_the_file_field_or_its_skip_reason() {
        let tmp = ai_memory_test_support::tempdir_outside_any_checkout();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("crates")).unwrap();
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join(".git"), "gitdir: ../repo/.git/worktrees/w\n").unwrap();
        let plain = tmp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let active = tmp.path().join("active");
        std::fs::create_dir_all(active.join(".git")).unwrap();
        std::fs::write(
            active.join(".ai-memory.toml"),
            "[capture]\nignore_paths = [\"secret/**\"]\n",
        )
        .unwrap();
        let read = |cwd: &Path, path: &str| {
            serde_json::json!({
                "session_id": "file-field", "cwd": cwd, "tool_name": "Read",
                "tool_input": { "file_path": path }, "tool_response": { "content": "x" },
            })
        };
        let patch = |cwd: &Path, headers: &str| {
            let mut body = ai_memory_hooks::tool_call_payload(
                AgentKind::Codex,
                "apply_patch",
                Some(&serde_json::json!({
                    "input": format!("*** Begin Patch\n{headers}*** End Patch")
                })),
                None,
            );
            body["session_id"] = "file-field".into();
            body["cwd"] = cwd.to_string_lossy().as_ref().into();
            body
        };
        let path = |p: &str| Some(serde_json::json!({ "version": 1, "path": p }));
        let skipped = |r: &str| Some(serde_json::json!({ "version": 1, "skipped": r }));
        let absolute = repo.join("src/a.rs").to_string_lossy().into_owned();
        let long = "a".repeat(ai_memory_core::FILE_PATH_MAX_CHARS + 1);
        let cases = [
            (
                "post-tool-use",
                "claude-code",
                read(&repo, "src/lib.rs"),
                path("src/lib.rs"),
            ),
            (
                "post-tool-use",
                "claude-code",
                read(&repo.join("crates"), "../README.md"),
                path("README.md"),
            ),
            (
                "post-tool-use",
                "claude-code",
                read(&repo, &absolute),
                path("src/a.rs"),
            ),
            (
                "post-tool-use",
                "claude-code",
                read(&worktree, "x.rs"),
                path("x.rs"),
            ),
            (
                "post-tool-use",
                "claude-code",
                read(&repo, "/etc/hosts"),
                skipped("outside_checkout"),
            ),
            (
                "post-tool-use",
                "claude-code",
                read(&plain, "x.rs"),
                skipped("no_checkout"),
            ),
            (
                "post-tool-use",
                "claude-code",
                read(&repo, &long),
                skipped("refused"),
            ),
            (
                "pre-tool-use",
                "claude-code",
                read(&repo, "src/lib.rs"),
                None,
            ),
            (
                "post-tool-use",
                "codex",
                patch(&repo, "*** Update File: a.rs\n*** Delete File: b.rs\n"),
                None,
            ),
            (
                "post-tool-use",
                "codex",
                patch(&repo, "*** Update File: one.rs\n"),
                path("one.rs"),
            ),
            (
                "post-tool-use",
                "claude-code",
                read(&active, "src/lib.rs"),
                path("src/lib.rs"),
            ),
            (
                "post-tool-use",
                "codex",
                patch(&active, "*** Update File: one.rs\n"),
                None,
            ),
        ];
        for (index, (event, agent, payload, expected)) in cases.into_iter().enumerate() {
            let body = spooled_body(
                tmp.path().join(format!("data-{index}")),
                event,
                agent,
                payload,
            )
            .await
            .unwrap_or_else(|| panic!("case {index}: nothing spooled"));
            assert_eq!(body.get(FILE_FIELD_KEY).cloned(), expected, "case {index}");
        }

        // A symlinked cwd is not resolved: a path under the link keys from the
        // link, and the target's own absolute path is outside the checkout
        // the lexical cwd names.
        #[cfg(unix)]
        {
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&repo, &link).unwrap();
            for (name, payload, expected) in [
                ("under", read(&link, "src/lib.rs"), path("src/lib.rs")),
                (
                    "target",
                    read(&link, &absolute),
                    skipped("outside_checkout"),
                ),
            ] {
                let body = spooled_body(
                    tmp.path().join(format!("data-link-{name}")),
                    "post-tool-use",
                    "claude-code",
                    payload,
                )
                .await
                .unwrap();
                assert_eq!(body.get(FILE_FIELD_KEY).cloned(), expected, "{name}");
            }
        }

        let ignored = spooled_body(
            tmp.path().join("data-ignored"),
            "post-tool-use",
            "claude-code",
            read(&active, "secret/key.pem"),
        )
        .await;
        assert_eq!(ignored, None, "an ignored path never leaves the machine");
    }

    #[tokio::test]
    async fn antigravity_pre_tool_capture_drop_still_allows_the_tool() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".ai-memory.toml"),
            "workspace = \"canonical\"\n[capture]\nignore_paths = [\"secret/**\"]\n",
        )
        .unwrap();
        let data_dir = tmp.path().join("data");
        let mut args = devin_hook_args("pre-tool-use");
        args.agent = "antigravity-cli".into();
        let mut stdout = Vec::new();
        let raw = serde_json::json!({"workspacePaths":[tmp.path()],"toolCall":{"name":"Edit","args":{"path":"secret/a"}}});
        assert!(cwd_query_suffix("antigravity-cli", &raw, None).contains("workspace=canonical"));
        run_with_payload(
            Some(data_dir.clone()),
            args,
            raw.to_string(),
            &mut stdout,
            |_, _| Err(std::io::Error::other("must not spawn")),
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"{\"decision\": \"allow\"}\n");
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)), 0);
    }

    #[tokio::test]
    async fn metadata_only_canonicalizes_supported_session_aliases() {
        for (key, value) in [
            ("session_id", serde_json::json!("one")),
            ("sessionId", serde_json::json!("two")),
            ("sessionID", serde_json::json!("three")),
            ("conversationId", serde_json::json!("four")),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            std::fs::write(
                tmp.path().join(".ai-memory.toml"),
                "[capture]\nunknown = true\n",
            )
            .unwrap();
            let data_dir = tmp.path().join("data");
            let mut raw = serde_json::json!({"cwd":tmp.path(),"tool_name":"Edit","tool_input":{"path":"secret"}});
            raw.as_object_mut()
                .unwrap()
                .insert(key.into(), value.clone());
            let mut stdout = Vec::new();
            run_with_payload(
                Some(data_dir.clone()),
                devin_hook_args("post-tool-use"),
                raw.to_string(),
                &mut stdout,
                |_, _| Ok(()),
            )
            .await
            .unwrap();
            let body: serde_json::Value = serde_json::from_str(
                &read_spooled_entries(&hook_spool::spool_dir(&data_dir))[0].body,
            )
            .unwrap();
            assert_eq!(body["session_id"], value, "{key}");
        }
    }

    fn grok_hook_args(event: &str, server_url: &str) -> HookArgs {
        HookArgs {
            event: event.into(),
            agent: "grok".into(),
            server_url: server_url.into(),
            auth_token: None,
            project_strategy: None,
            check_capture: false,
            capture_assistant: false,
            expected_profile: None,
            chain_command_b64: None,
            capture_mode: None,
        }
    }

    #[tokio::test]
    async fn antigravity_post_tool_use_spools_enriched_output() {
        let tmp = tempfile::tempdir().unwrap();
        let artifact_dir = tmp.path().join("brain").join("conv-123");
        let step_dir = artifact_dir
            .join(".system_generated")
            .join("steps")
            .join("7");
        std::fs::create_dir_all(&step_dir).unwrap();
        std::fs::write(
            step_dir.join("output.txt"),
            "npm test passed with 0 errors\n",
        )
        .unwrap();

        let data_dir = tmp.path().join("data");
        let raw = serde_json::json!({
            "conversationId": "conv-123",
            "workspacePaths": [tmp.path().to_str().unwrap()],
            "toolCall": {
                "name": "run_command",
                "args": {
                    "CommandLine": "npm test"
                }
            },
            "stepIdx": 7,
            "artifactDirectoryPath": artifact_dir.to_str().unwrap()
        });

        let mut stdout = Vec::new();
        let args = HookArgs {
            event: "post-tool-use".into(),
            agent: "antigravity-cli".into(),
            server_url: "http://127.0.0.1:41399".into(),
            auth_token: None,
            project_strategy: None,
            check_capture: false,
            capture_assistant: false,
            expected_profile: None,
            chain_command_b64: None,
            capture_mode: None,
        };

        run_with_payload(
            Some(data_dir.clone()),
            args,
            raw.to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        let spooled = read_spooled_entries(&hook_spool::spool_dir(&data_dir));
        assert_eq!(spooled.len(), 1);
        let body: serde_json::Value = serde_json::from_str(&spooled[0].body).unwrap();
        assert_eq!(
            body.get("tool_response")
                .and_then(serde_json::Value::as_str),
            Some("npm test passed with 0 errors")
        );
    }

    fn kimi_hook_args(event: &str, server_url: &str) -> HookArgs {
        HookArgs {
            event: event.into(),
            agent: "kimi-code".into(),
            server_url: server_url.into(),
            auth_token: None,
            project_strategy: None,
            check_capture: false,
            capture_assistant: false,
            expected_profile: None,
            chain_command_b64: None,
            capture_mode: None,
        }
    }

    fn kiro_hook_args(event: &str, server_url: &str) -> HookArgs {
        HookArgs {
            event: event.into(),
            agent: "kiro-cli".into(),
            server_url: server_url.into(),
            auth_token: None,
            project_strategy: None,
            check_capture: false,
            capture_assistant: false,
            expected_profile: None,
            chain_command_b64: None,
            capture_mode: None,
        }
    }

    fn copilot_cli_hook_args(event: &str, server_url: &str) -> HookArgs {
        HookArgs {
            event: event.into(),
            agent: "copilot-cli".into(),
            server_url: server_url.into(),
            auth_token: None,
            project_strategy: None,
            check_capture: false,
            capture_assistant: false,
            expected_profile: None,
            chain_command_b64: None,
            capture_mode: None,
        }
    }

    fn antigravity_hook_args(event: &str, server_url: &str) -> HookArgs {
        HookArgs {
            event: event.into(),
            agent: "antigravity-cli".into(),
            server_url: server_url.into(),
            auth_token: None,
            project_strategy: None,
            check_capture: false,
            capture_assistant: false,
            expected_profile: None,
            chain_command_b64: None,
            capture_mode: None,
        }
    }

    /// Recording HTTP stub: replies to every request with `status`/`body` and
    /// streams each request head back so tests can assert which endpoints the
    /// hook touched (session-start also drains the spool, so POSTs to `/hook`
    /// are legitimate traffic here — only `GET /handoff` is interesting).
    async fn serve_requests(
        status: &'static str,
        body: &'static str,
    ) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = [0_u8; 8192];
                let read = stream.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..read]).into_owned();
                // Another local process may probe any fresh loopback port with
                // `GET /`; no hook request targets the root, so it is not one
                // of ours and must not count as traffic.
                if !request.starts_with("GET / ") {
                    let _ = tx.send(request);
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        (format!("http://{addr}"), rx)
    }

    /// Wait briefly for the first recorded request (if any).
    async fn first_request(
        requests: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    ) -> Option<String> {
        tokio::time::timeout(Duration::from_millis(500), requests.recv())
            .await
            .ok()
            .flatten()
    }

    #[tokio::test]
    async fn antigravity_initial_invocation_fetches_with_native_output_contract() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "AGY-HANDOFF").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().join("data")),
            antigravity_hook_args("session-start", &base),
            serde_json::json!({
                "invocationNum": 0,
                "initialNumSteps": 0,
                "conversationId": "agy-conversation",
                "workspacePaths": [tmp.path()]
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        let output: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(
            output,
            serde_json::json!({
                "injectSteps": [{"systemMessage": {"systemMessage": "AGY-HANDOFF"}}]
            })
        );
        let mut recorded = Vec::new();
        while let Some(request) = first_request(&mut requests).await {
            recorded.push(request);
        }
        assert!(
            recorded
                .iter()
                .any(|request| request.starts_with("POST /hook")),
            "{recorded:?}"
        );
        assert!(
            recorded.iter().any(|request| {
                request.starts_with("GET /handoff?")
                    && request.contains("session_id=agy-conversation")
            }),
            "{recorded:?}"
        );
    }

    #[tokio::test]
    async fn antigravity_second_turn_of_a_conversation_does_not_restart_the_session() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let payload = serde_json::json!({
            "invocationNum": 0,
            "conversationId": "agy-conversation",
            "workspacePaths": [tmp.path()]
        })
        .to_string();
        let (base, _first) = serve_requests("200 OK", "AGY-HANDOFF").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            antigravity_hook_args("session-start", &base),
            payload.clone(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        let (base, mut requests) = serve_requests("200 OK", "MUST-NOT-BE-CONSUMED").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            antigravity_hook_args("session-start", &base),
            payload,
            &mut stdout,
            |_, _| Err(std::io::Error::other("must not spawn")),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        assert!(first_request(&mut requests).await.is_none());
    }

    /// A re-read of the same prompt keeps its key (the server drops it), while
    /// a rewind's new prompt that reuses the step number gets a new one.
    #[test]
    fn antigravity_prompt_ingest_key_follows_step_time_and_text() {
        let prompt = |text: &str, created_at: Option<&str>| ai_memory_hooks::TranscriptPrompt {
            step_index: Some(4),
            line_offset: 0,
            text: text.into(),
            created_at: created_at.map(Into::into),
        };
        let at = Some("2026-10-18T10:00:00Z");
        let key = antigravity_prompt_ingest_key("conv", &prompt("fix the parser", at));
        assert_eq!(
            key,
            antigravity_prompt_ingest_key("conv", &prompt("fix the parser", at)),
            "a repeated read is deduplicated"
        );
        for other in [
            antigravity_prompt_ingest_key("conv", &prompt("rewound prompt", at)),
            antigravity_prompt_ingest_key(
                "conv",
                &prompt("fix the parser", Some("2026-10-18T11:00:00Z")),
            ),
            antigravity_prompt_ingest_key("other-conv", &prompt("fix the parser", at)),
        ] {
            assert_ne!(key, other);
        }
        assert!(key.starts_with("agy_") && key.len() == 64);
    }

    /// A concurrent native SessionStart and first-turn PreInvocation race
    /// for the same marker: exactly one of them may claim the start (and so
    /// the handoff); a later boundary of the same conversation never does.
    #[test]
    fn antigravity_conversation_start_is_claimed_exactly_once_under_races() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("briefed").join("agy-start-race");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let winners = (0..8)
            .map(|_| {
                let marker = marker.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    claim_conversation_start(&marker)
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(|won| *won)
            .count();
        assert_eq!(winners, 1, "exactly one boundary claims the start");
        assert!(marker.is_file());
        assert!(
            !claim_conversation_start(&marker),
            "a later turn never re-claims"
        );
        // Control: another conversation still claims its own start.
        let other = tmp.path().join("briefed").join("agy-start-other");
        assert!(claim_conversation_start(&other));
    }

    #[test]
    fn antigravity_conversation_marker_is_keyed_by_a_sanitized_conversation_id() {
        let dir = Path::new("/d");
        assert_eq!(
            antigravity_conversation_start_marker(
                dir,
                &serde_json::json!({"conversationId": "a/b"}),
                None
            ),
            Some(dir.join("briefed").join("agy-start-a_b"))
        );
        assert_eq!(
            antigravity_conversation_start_marker(
                dir,
                &serde_json::json!({"conversationId": "a/b"}),
                Some("run/1")
            ),
            Some(dir.join("briefed").join("agy-start-a_b@run_1"))
        );
        for raw in [
            serde_json::json!({}),
            serde_json::json!({"conversationId": "  "}),
            serde_json::json!({"conversationId": 7}),
        ] {
            assert!(
                antigravity_conversation_start_marker(dir, &raw, Some("run")).is_none(),
                "{raw}"
            );
        }
    }

    #[tokio::test]
    async fn antigravity_later_invocation_has_no_capture_or_handoff_side_effects() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let (base, mut requests) = serve_requests("200 OK", "MUST-NOT-BE-CONSUMED").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            antigravity_hook_args("session-start", &base),
            serde_json::json!({
                "invocationNum": 4,
                "initialNumSteps": 12,
                "conversationId": "agy-conversation",
                "workspacePaths": [tmp.path()]
            })
            .to_string(),
            &mut stdout,
            |_, _| Err(std::io::Error::other("must not spawn")),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        assert!(first_request(&mut requests).await.is_none());
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)), 0);
    }

    #[tokio::test]
    async fn antigravity_native_session_start_delivers_a_persistent_handoff_once() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let (base, mut requests) = serve_requests("200 OK", "AGY-HANDOFF").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            antigravity_hook_args("session-start", &base),
            serde_json::json!({
                "conversationId": "agy-native",
                "workspacePaths": [tmp.path()],
                "modelName": "gemini-3-pro"
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        let output: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(
            output,
            serde_json::json!({
                "injectSteps": [{"systemMessage": {"systemMessage": "AGY-HANDOFF"}}]
            })
        );
        let mut recorded = Vec::new();
        while let Some(request) = first_request(&mut requests).await {
            recorded.push(request);
        }
        assert!(
            recorded.iter().any(|request| {
                request.starts_with("GET /handoff?") && request.contains("session_id=agy-native")
            }),
            "{recorded:?}"
        );

        // The first turn's PreInvocation follows at once, under the current
        // rendering and under the one earlier installs carry; neither starts
        // the conversation again nor claims a second handoff.
        let spooled = hook_spool::spool_len(&hook_spool::spool_dir(&data_dir));
        let (base, mut requests) = serve_requests("200 OK", "MUST-NOT-BE-CONSUMED").await;
        for event in [ANTIGRAVITY_PRE_INVOCATION_EVENT, "session-start"] {
            let mut stdout = Vec::new();
            run_with_payload(
                Some(data_dir.clone()),
                antigravity_hook_args(event, &base),
                serde_json::json!({
                    "invocationNum": 0,
                    "initialNumSteps": 1,
                    "conversationId": "agy-native",
                    "workspacePaths": [tmp.path()]
                })
                .to_string(),
                &mut stdout,
                |_, _| Err(std::io::Error::other("must not spawn")),
            )
            .await
            .unwrap();
            assert_eq!(stdout, b"{}\n", "{event}");
        }
        assert!(first_request(&mut requests).await.is_none());
        assert_eq!(
            hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)),
            spooled,
            "a turn start posts no event of its own"
        );
    }

    #[tokio::test]
    async fn antigravity_first_pre_invocation_starts_the_conversation_without_session_start() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let (base, mut requests) = serve_requests("200 OK", "AGY-HANDOFF").await;
        let turn = serde_json::json!({
            "invocationNum": 0,
            "initialNumSteps": 1,
            "conversationId": "agy-old-build",
            "workspacePaths": [tmp.path()]
        })
        .to_string();
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            antigravity_hook_args(ANTIGRAVITY_PRE_INVOCATION_EVENT, &base),
            turn.clone(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        let output: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(
            output,
            serde_json::json!({
                "injectSteps": [{"systemMessage": {"systemMessage": "AGY-HANDOFF"}}]
            })
        );
        let mut recorded = Vec::new();
        while let Some(request) = first_request(&mut requests).await {
            recorded.push(request);
        }
        assert!(
            recorded
                .iter()
                .any(|request| request.contains("event=session-start")),
            "the fallback posts a session-start: {recorded:?}"
        );
        assert!(
            recorded.iter().any(|request| {
                request.starts_with("GET /handoff?") && request.contains("session_id=agy-old-build")
            }),
            "{recorded:?}"
        );

        let (base, mut requests) = serve_requests("200 OK", "MUST-NOT-BE-CONSUMED").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir),
            antigravity_hook_args(ANTIGRAVITY_PRE_INVOCATION_EVENT, &base),
            turn,
            &mut stdout,
            |_, _| Err(std::io::Error::other("must not spawn")),
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"{}\n");
        assert!(first_request(&mut requests).await.is_none());
    }

    /// `<home>/.gemini/antigravity/brain/<conversation>/.system_generated/logs/transcript.jsonl`.
    fn agy_transcript(home: &Path, conversation: &str) -> PathBuf {
        let logs = home
            .join(".gemini/antigravity/brain")
            .join(conversation)
            .join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        logs.join("transcript.jsonl")
    }

    fn append_user_input(transcript: &Path, step: u64, text: &str) {
        use std::io::Write as _;
        let line = serde_json::json!({
            "step_index": step,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-10-18T10:00:00Z",
            "content": text,
        });
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(transcript)
            .unwrap();
        writeln!(file, "{line}").unwrap();
    }

    fn agy_event_payload(
        conversation: &str,
        workspace: &Path,
        transcript: &Path,
        extra: serde_json::Value,
    ) -> String {
        let mut payload = serde_json::json!({
            "conversationId": conversation,
            "workspacePaths": [workspace],
            "transcriptPath": transcript,
            "artifactDirectoryPath": transcript.parent().unwrap().parent().unwrap().parent().unwrap(),
            "modelName": "gemini-3-pro",
        });
        for (key, value) in extra.as_object().unwrap() {
            payload[key] = value.clone();
        }
        payload.to_string()
    }

    async fn run_agy_hook(data_dir: &Path, home: &Path, event: &str, payload: String) {
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.to_path_buf()),
            antigravity_hook_args(event, &dead_server_url()),
            payload,
            &mut stdout,
            |_, _| Ok(()),
            Some(home.to_path_buf()),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
    }

    /// The spooled entries, removed from the spool (whose test capacity is
    /// three) so a longer sequence can keep spooling.
    fn take_spooled_entries(data_dir: &Path) -> Vec<hook_spool::SpoolEntry> {
        let spool = hook_spool::spool_dir(data_dir);
        let entries = read_spooled_entries(&spool);
        for entry in std::fs::read_dir(&spool).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("json") {
                std::fs::remove_file(path).unwrap();
            }
        }
        entries
    }

    fn event_names(entries: &[hook_spool::SpoolEntry]) -> Vec<(String, Option<String>)> {
        entries
            .iter()
            .map(|entry| {
                let body: serde_json::Value = serde_json::from_str(&entry.body).unwrap();
                (
                    query_param(&entry.url, "event").unwrap().to_owned(),
                    body.get("prompt")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                )
            })
            .collect()
    }

    fn spooled_events(data_dir: &Path) -> Vec<(String, Option<String>)> {
        event_names(&read_spooled_entries(&hook_spool::spool_dir(data_dir)))
    }

    /// A prompt the spool refused at capacity stays unread, so the next turn
    /// start, with room in the spool, still sends it (#3256).
    #[tokio::test]
    async fn antigravity_prompt_refused_at_spool_capacity_is_sent_by_the_next_turn() {
        let tmp = tempfile::tempdir().unwrap();
        let (data_dir, home, workspace) = (
            tmp.path().join("data"),
            tmp.path().join("home"),
            tmp.path().join("repo"),
        );
        std::fs::create_dir_all(&workspace).unwrap();
        let conversation = "6f0e1d2c-3b4a-4596-8a7b-1c2d3e4f5a6b";
        let transcript = agy_transcript(&home, conversation);
        let payload = |extra: serde_json::Value| {
            agy_event_payload(conversation, &workspace, &transcript, extra)
        };
        run_agy_hook(
            &data_dir,
            &home,
            "session-start",
            payload(serde_json::json!({})),
        )
        .await;
        take_spooled_entries(&data_dir);
        append_user_input(&transcript, 1, "Prompt the full spool refused");

        // The test build caps the spool at three entries.
        let spool = hook_spool::spool_dir(&data_dir);
        let placeholders: Vec<_> = (0..3)
            .map(|n| spool.join(format!("placeholder-{n}.json")))
            .collect();
        for path in &placeholders {
            std::fs::write(path, b"{}").unwrap();
        }
        let turn = payload(serde_json::json!({"invocationNum": 0}));
        run_agy_hook(
            &data_dir,
            &home,
            ANTIGRAVITY_PRE_INVOCATION_EVENT,
            turn.clone(),
        )
        .await;
        assert_eq!(hook_spool::spool_len(&spool), 3, "nothing was queued");

        for path in &placeholders {
            std::fs::remove_file(path).unwrap();
        }
        run_agy_hook(&data_dir, &home, ANTIGRAVITY_PRE_INVOCATION_EVENT, turn).await;
        assert_eq!(
            spooled_events(&data_dir),
            [(
                "user-prompt".to_owned(),
                Some("Prompt the full spool refused".to_owned())
            )]
        );
    }

    /// No Antigravity event carries the prompt; the transcript does. Each is
    /// spooled once as a `user-prompt`: after the start, at the start of its
    /// turn, and ahead of a Stop that found it unread, so the turn
    /// checkpoint the Stop publishes includes it.
    #[tokio::test]
    async fn antigravity_transcript_prompts_are_spooled_once_in_turn_order() {
        let tmp = tempfile::tempdir().unwrap();
        let (data_dir, home, workspace) = (
            tmp.path().join("data"),
            tmp.path().join("home"),
            tmp.path().join("repo"),
        );
        std::fs::create_dir_all(&workspace).unwrap();
        let conversation = "ec33ebf9-0cba-4100-8142-c61503f6c587";
        let transcript = agy_transcript(&home, conversation);
        let payload = |extra: serde_json::Value| {
            agy_event_payload(conversation, &workspace, &transcript, extra)
        };
        append_user_input(&transcript, 0, "Fix the login redirect");

        let mut entries = Vec::new();
        run_agy_hook(
            &data_dir,
            &home,
            "session-start",
            payload(serde_json::json!({})),
        )
        .await;
        entries.extend(take_spooled_entries(&data_dir));
        let pre_invocation = ANTIGRAVITY_PRE_INVOCATION_EVENT;
        for counter in [0, 1, 2] {
            run_agy_hook(
                &data_dir,
                &home,
                pre_invocation,
                payload(serde_json::json!({"invocationNum": counter})),
            )
            .await;
            entries.extend(take_spooled_entries(&data_dir));
        }
        append_user_input(&transcript, 4, "Add a regression test");
        run_agy_hook(
            &data_dir,
            &home,
            pre_invocation,
            payload(serde_json::json!({"invocationNum": 0})),
        )
        .await;
        entries.extend(take_spooled_entries(&data_dir));
        append_user_input(&transcript, 9, "Also update the docs");
        let stop = payload(serde_json::json!({
            "executionNum": 0,
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
        }));
        run_agy_hook(&data_dir, &home, "stop", stop.clone()).await;
        entries.extend(take_spooled_entries(&data_dir));
        // A repeated Stop finds nothing new.
        run_agy_hook(&data_dir, &home, "stop", stop).await;
        entries.extend(take_spooled_entries(&data_dir));

        let prompt = |text: &str| ("user-prompt".to_owned(), Some(text.to_owned()));
        assert_eq!(
            event_names(&entries),
            [
                ("session-start".to_owned(), None),
                prompt("Fix the login redirect"),
                prompt("Add a regression test"),
                prompt("Also update the docs"),
                ("stop".to_owned(), None),
                ("stop".to_owned(), None),
            ]
        );

        let first = &entries[1];
        let body: serde_json::Value = serde_json::from_str(&first.body).unwrap();
        assert_eq!(body["conversationId"], conversation);
        assert_eq!(body["workspacePaths"], serde_json::json!([workspace]));
        assert_eq!(body["occurred_at"], "2026-10-18T10:00:00Z");
        assert!(body.get("transcriptPath").is_none(), "{body}");
        let key = query_param(&first.url, "ingest_key").unwrap();
        assert!(key.starts_with("agy_") && key.len() == 64, "{key}");
        let expected_key = antigravity_prompt_ingest_key(
            conversation,
            &ai_memory_hooks::TranscriptPrompt {
                step_index: Some(0),
                line_offset: 0,
                text: "Fix the login redirect".into(),
                created_at: Some("2026-10-18T10:00:00Z".into()),
            },
        );
        assert_eq!(
            key, expected_key,
            "stable per conversation, step, time and text"
        );
        assert_eq!(query_param(&first.url, "agent"), Some("antigravity-cli"));
        // The prompt is scoped exactly like the event it rode with.
        let scope = |url: &str| {
            url.split('?')
                .nth(1)
                .unwrap()
                .split('&')
                .filter(|part| !part.starts_with("event=") && !part.starts_with("ingest_key="))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(scope(&first.url), scope(&entries[4].url));
        assert!(antigravity_transcript_prompts_captured(
            &data_dir,
            conversation
        ));
        assert!(!antigravity_transcript_prompts_captured(
            &data_dir,
            "agy-other"
        ));
    }

    /// Adversarial: `transcriptPath` is payload input and the hook uploads
    /// what it reads. Only the named conversation's own transcript under the
    /// home's Antigravity data directories is read; a forged path outside
    /// it, or another conversation's transcript, yields no prompt.
    #[tokio::test]
    async fn antigravity_transcript_reads_are_confined_to_the_conversations_own_logs() {
        let tmp = tempfile::tempdir().unwrap();
        let (home, workspace) = (tmp.path().join("home"), tmp.path().join("repo"));
        std::fs::create_dir_all(&workspace).unwrap();
        let foreign = agy_transcript(&tmp.path().join("elsewhere"), "agy-a");
        append_user_input(&foreign, 0, "outside the home");
        let other = agy_transcript(&home, "agy-b");
        append_user_input(&other, 0, "another conversation");
        let secret = home.join("notes.jsonl");
        std::fs::write(
            &secret,
            "{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"content\":\"secret\"}\n",
        )
        .unwrap();
        let stop = serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true});
        for (case, path) in [
            ("foreign", &foreign),
            ("other", &other),
            ("secret", &secret),
        ] {
            let data_dir = tmp.path().join(format!("data-{case}"));
            run_agy_hook(
                &data_dir,
                &home,
                "stop",
                agy_event_payload("agy-a", &workspace, path, stop.clone()),
            )
            .await;
            assert_eq!(
                spooled_events(&data_dir),
                [("stop".to_owned(), None)],
                "{case}"
            );
            assert!(!antigravity_transcript_prompts_captured(&data_dir, "agy-a"));
        }
        // Control: the conversation's own transcript is read.
        let own = agy_transcript(&home, "agy-a");
        append_user_input(&own, 0, "own prompt");
        let data_dir = tmp.path().join("data-own");
        run_agy_hook(
            &data_dir,
            &home,
            "stop",
            agy_event_payload("agy-a", &workspace, &own, stop),
        )
        .await;
        assert_eq!(
            spooled_events(&data_dir),
            [
                ("user-prompt".to_owned(), Some("own prompt".to_owned())),
                ("stop".to_owned(), None)
            ]
        );
    }

    /// End-to-end native hook test for opt-in Antigravity ACP transcript roots
    /// (#2453): unconfigured extra roots and repo-local `.ai-memory.toml`
    /// cannot widen transcript containment, while operator-owned
    /// `<data_dir>/config.toml` `[capture] antigravity_transcript_roots` and
    /// `AI_MEMORY_ANTIGRAVITY_TRANSCRIPT_ROOTS` allow reading the ACP
    /// conversation's own transcript.
    #[tokio::test]
    async fn antigravity_acp_extra_transcript_roots_are_operator_configured_only() {
        let tmp = tempfile::tempdir().unwrap();
        let (home, workspace, acp_root) = (
            tmp.path().join("home"),
            tmp.path().join("repo"),
            tmp.path().join("acp-brain"),
        );
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let acp_logs = acp_root.join("acp-conv-1/.system_generated/logs");
        std::fs::create_dir_all(&acp_logs).unwrap();
        let acp_transcript = acp_logs.join("transcript.jsonl");
        std::fs::write(&acp_transcript, "").unwrap();
        append_user_input(&acp_transcript, 0, "acp user prompt");
        let stop = serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true});

        // 1. Unconfigured: ACP root is outside `~/.gemini/<app>/brain` and
        //    spools no user-prompt.
        let data_unconfigured = tmp.path().join("data-unconfigured");
        run_agy_hook(
            &data_unconfigured,
            &home,
            "stop",
            agy_event_payload("acp-conv-1", &workspace, &acp_transcript, stop.clone()),
        )
        .await;
        assert_eq!(
            spooled_events(&data_unconfigured),
            [("stop".to_owned(), None)]
        );
        assert!(!antigravity_transcript_prompts_captured(
            &data_unconfigured,
            "acp-conv-1"
        ));

        // 2. Adversarial: a repository-local `.ai-memory.toml` declaring
        //    `[capture] antigravity_transcript_roots` MUST NOT inject a root.
        let acp_root_toml = toml_edit::Value::from(acp_root.to_str().unwrap()).to_string();
        std::fs::write(
            workspace.join(".ai-memory.toml"),
            format!("[capture]\nantigravity_transcript_roots = [{acp_root_toml}]\n"),
        )
        .unwrap();
        let data_marker = tmp.path().join("data-marker");
        run_agy_hook(
            &data_marker,
            &home,
            "stop",
            agy_event_payload("acp-conv-1", &workspace, &acp_transcript, stop.clone()),
        )
        .await;
        assert_eq!(spooled_events(&data_marker), [("stop".to_owned(), None)]);
        assert!(!antigravity_transcript_prompts_captured(
            &data_marker,
            "acp-conv-1"
        ));

        // 3. Operator `<data_dir>/config.toml`: spools `user-prompt` + `stop`.
        let data_config = tmp.path().join("data-config");
        std::fs::create_dir_all(&data_config).unwrap();
        std::fs::write(
            data_config.join("config.toml"),
            format!("[capture]\nantigravity_transcript_roots = [{acp_root_toml}]\n"),
        )
        .unwrap();
        run_agy_hook(
            &data_config,
            &home,
            "stop",
            agy_event_payload("acp-conv-1", &workspace, &acp_transcript, stop.clone()),
        )
        .await;
        assert_eq!(
            spooled_events(&data_config),
            [
                ("user-prompt".to_owned(), Some("acp user prompt".to_owned())),
                ("stop".to_owned(), None),
            ]
        );
        assert!(antigravity_transcript_prompts_captured(
            &data_config,
            "acp-conv-1"
        ));

        // 4. Operator env `AI_MEMORY_ANTIGRAVITY_TRANSCRIPT_ROOTS` (via
        //    injectable `RuntimeEnv`): spools `user-prompt` + `stop`.
        let data_env = tmp.path().join("data-env");
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_env.clone()),
            antigravity_hook_args("stop", &dead_server_url()),
            agy_event_payload("acp-conv-1", &workspace, &acp_transcript, stop),
            &mut stdout,
            |_, _| Ok(()),
            Some(home),
            RuntimeEnv::with_process_env_for_tests(&[(
                ANTIGRAVITY_TRANSCRIPT_ROOTS_ENV,
                acp_root.to_str().unwrap(),
            )]),
        )
        .await
        .unwrap();
        assert_eq!(
            spooled_events(&data_env),
            [
                ("user-prompt".to_owned(), Some("acp user prompt".to_owned())),
                ("stop".to_owned(), None),
            ]
        );
        assert!(antigravity_transcript_prompts_captured(
            &data_env,
            "acp-conv-1"
        ));
    }

    /// A repository the allowlist leaves out emits nothing, prompts included,
    /// and its transcript is not even read.
    #[tokio::test]
    async fn antigravity_transcript_prompts_follow_the_capture_allowlist() {
        let tmp = tempfile::tempdir().unwrap();
        let (data_dir, home, workspace) = (
            tmp.path().join("data"),
            tmp.path().join("home"),
            tmp.path().join("repo"),
        );
        std::fs::create_dir_all(&workspace).unwrap();
        let transcript = agy_transcript(&home, "agy-a");
        append_user_input(&transcript, 0, "unmarked repository");
        let mut args = antigravity_hook_args("stop", &dead_server_url());
        args.capture_mode = Some(crate::cli::CaptureModeArg::Allowlist);
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            args,
            agy_event_payload(
                "agy-a",
                &workspace,
                &transcript,
                serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true}),
            ),
            &mut stdout,
            |_, _| Ok(()),
            Some(home),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)), 0);
        assert!(!antigravity_transcript_prompts_captured(&data_dir, "agy-a"));
    }

    #[tokio::test]
    async fn antigravity_stop_emits_decision_field_on_capture_and_early_return() {
        let tmp = tempfile::tempdir().unwrap();
        let (data_dir, home, workspace) = (
            tmp.path().join("data"),
            tmp.path().join("home"),
            tmp.path().join("repo"),
        );
        std::fs::create_dir_all(&workspace).unwrap();
        let transcript = agy_transcript(&home, "agy-stop");
        append_user_input(&transcript, 0, "check stop output");

        // Early-return path: allowlist drops an unmarked repository.
        let mut dropped_args = antigravity_hook_args("stop", &dead_server_url());
        dropped_args.capture_mode = Some(crate::cli::CaptureModeArg::Allowlist);
        let mut dropped_stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            dropped_args,
            agy_event_payload(
                "agy-stop",
                &workspace,
                &transcript,
                serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true}),
            ),
            &mut dropped_stdout,
            |_, _| Ok(()),
            Some(home.clone()),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
        assert_eq!(
            String::from_utf8(dropped_stdout).unwrap().trim(),
            r#"{"decision":""}"#
        );

        // Normal capture path.
        let mut captured_args = antigravity_hook_args("stop", &dead_server_url());
        captured_args.capture_mode = Some(crate::cli::CaptureModeArg::Denylist);
        let mut captured_stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_dir),
            captured_args,
            agy_event_payload(
                "agy-stop",
                &workspace,
                &transcript,
                serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true}),
            ),
            &mut captured_stdout,
            |_, _| Ok(()),
            Some(home),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
        assert_eq!(
            String::from_utf8(captured_stdout).unwrap().trim(),
            r#"{"decision":""}"#
        );
    }

    #[test]
    fn antigravity_transcript_cursor_store_is_atomic_and_bounded() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("hook-state/antigravity-transcripts");
        let cursor = ai_memory_hooks::TranscriptCursor {
            file: Some("transcript.jsonl".into()),
            head: Some("0123456789abcdef".into()),
            offset: 42,
            last_step: Some(3),
            last_reply_step: None,
            reply_offset: None,
            resync: false,
            prompts: 2,
        };
        let path = antigravity_transcript_cursor_path(tmp.path(), "a/b");
        assert_eq!(path, dir.join("a_b.json"));
        store_antigravity_transcript_cursor(&path, &cursor);
        assert_eq!(load_antigravity_transcript_cursor(&path), cursor);
        assert!(antigravity_transcript_prompts_captured(tmp.path(), "a/b"));
        // Corrupt state reads as a fresh cursor rather than failing the hook.
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(
            load_antigravity_transcript_cursor(&path),
            ai_memory_hooks::TranscriptCursor::default()
        );
        std::fs::write(
            &path,
            vec![0_u8; (MAX_ANTIGRAVITY_TRANSCRIPT_CURSOR_BYTES + 1) as usize],
        )
        .unwrap();
        assert_eq!(
            load_antigravity_transcript_cursor(&path),
            ai_memory_hooks::TranscriptCursor::default()
        );
        let unrelated = dir.join("keep.lock");
        std::fs::write(&unrelated, b"not a cursor").unwrap();
        for n in 0..MAX_ANTIGRAVITY_TRANSCRIPT_CURSORS + 5 {
            store_antigravity_transcript_cursor(
                &antigravity_transcript_cursor_path(tmp.path(), &format!("c{n}")),
                &cursor,
            );
        }
        let names = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".json"))
            .collect::<Vec<_>>();
        assert!(
            names.len() <= MAX_ANTIGRAVITY_TRANSCRIPT_CURSORS,
            "{}",
            names.len()
        );
        assert!(
            names.iter().all(|name| name.ends_with(".json")),
            "{names:?}"
        );
        assert_eq!(std::fs::read(unrelated).unwrap(), b"not a cursor");
        assert!(!std::fs::read_dir(&dir).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp")
        }));
    }

    #[test]
    fn antigravity_transcript_read_deadline_does_not_wait_for_blocked_work() {
        assert_eq!(run_before_deadline(Duration::from_secs(1), || 42), Some(42));

        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let result = run_before_deadline(Duration::from_millis(20), move || blocked.recv());
        drop(release);
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn kiro_session_start_prints_handoff_verbatim() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "KIRO-HANDOFF").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().join("data")),
            kiro_hook_args("session-start", &base),
            serde_json::json!({
                "session_id": "kiro-session",
                "cwd": tmp.path()
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"KIRO-HANDOFF\n");
        let mut recorded = Vec::new();
        while let Some(request) = first_request(&mut requests).await {
            recorded.push(request);
        }
        assert!(
            recorded.iter().any(|request| {
                request.starts_with("GET /handoff?")
                    && request.contains("agent=kiro-cli")
                    && request.contains("session_id=kiro-session")
            }),
            "{recorded:?}"
        );
    }

    /// Under external capture (`AI_MEMORY_CAPTURE_OWNER` set) the owner's own
    /// runs share the project with the captured harness, so EVERY handoff-
    /// delivery front door must only *offer* the pending baton, never consume
    /// it: each `/handoff` fetch carries `claim=0`. Covers all four doors that
    /// would otherwise claim — SessionStart, Kimi's UserPromptSubmit, Hermes'
    /// pre_llm_call and Grok's PostToolUse — so dropping `claim=0` from any one
    /// bites here. A run without the variable claims as usual (#2148).
    #[tokio::test]
    async fn external_capture_offers_the_baton_at_every_handoff_front_door() {
        // The recorded `GET /handoff` a hook sends for `agent`/`event` with a
        // payload built against a per-case temp directory, under `runtime_env`.
        async fn handoff_request(
            agent: &str,
            event: &str,
            payload: impl FnOnce(&Path) -> String,
            runtime_env: RuntimeEnv,
        ) -> String {
            let tmp = tempfile::tempdir().unwrap();
            let (base, mut requests) = serve_requests("200 OK", "FRONT-DOOR-HANDOFF").await;
            let args = HookArgs {
                event: event.into(),
                agent: agent.into(),
                server_url: base.clone(),
                auth_token: None,
                project_strategy: None,
                check_capture: false,
                capture_assistant: false,
                capture_mode: None,
                expected_profile: None,
                chain_command_b64: None,
            };
            let mut stdout = Vec::new();
            run_with_payload_in_home(
                Some(tmp.path().join("data")),
                args,
                payload(tmp.path()),
                &mut stdout,
                |_, _| Ok(()),
                None,
                runtime_env,
            )
            .await
            .unwrap();
            let mut recorded = Vec::new();
            while let Some(request) = first_request(&mut requests).await {
                recorded.push(request);
            }
            recorded
                .into_iter()
                .find(|request| request.starts_with("GET /handoff?"))
                .unwrap_or_else(|| panic!("{agent}/{event} fetched no handoff"))
        }

        let capture = || {
            RuntimeEnv::with_process_env_for_tests(&[("AI_MEMORY_CAPTURE_OWNER", "owner.robot")])
        };
        let session_payload =
            |cwd: &Path| serde_json::json!({ "session_id": "owner", "cwd": cwd }).to_string();

        let start =
            handoff_request("claude-code", "session-start", session_payload, capture()).await;
        assert!(start.contains("claim=0"), "SessionStart: {start}");

        let kimi = handoff_request(
            "kimi-code",
            "user-prompt-submit",
            session_payload,
            capture(),
        )
        .await;
        assert!(kimi.contains("claim=0"), "Kimi UserPromptSubmit: {kimi}");

        let hermes = handoff_request(
            "hermes",
            "user-prompt-submit",
            |cwd| hermes_payload("pre_llm_call", cwd, pre_llm_call_extra(true)),
            capture(),
        )
        .await;
        assert!(hermes.contains("claim=0"), "Hermes pre_llm_call: {hermes}");

        let grok = handoff_request(
            "grok",
            "post-tool-use",
            |cwd| {
                serde_json::json!({ "session_id": "owner", "cwd": cwd, "tool_name": "read_file" })
                    .to_string()
            },
            capture(),
        )
        .await;
        assert!(grok.contains("claim=0"), "Grok PostToolUse: {grok}");

        // Control: without external capture the same start claims (no claim=0).
        let normal = handoff_request(
            "claude-code",
            "session-start",
            session_payload,
            RuntimeEnv::with_process_env_for_tests(&[]),
        )
        .await;
        assert!(
            !normal.contains("claim=0"),
            "a non-captured start still claims the baton: {normal}"
        );
    }

    #[tokio::test]
    async fn copilot_cli_session_start_prints_top_level_handoff_envelope() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "COPILOT-HANDOFF").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().join("data")),
            copilot_cli_hook_args("session-start", &base),
            serde_json::json!({
                "session_id": "copilot-session",
                "cwd": tmp.path()
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
        assert_eq!(
            envelope,
            serde_json::json!({"additionalContext": "COPILOT-HANDOFF"})
        );
        assert!(
            envelope.get("hookSpecificOutput").is_none(),
            "Copilot reads the top-level SessionStart envelope"
        );
        let mut recorded = Vec::new();
        while let Some(request) = first_request(&mut requests).await {
            recorded.push(request);
        }
        assert!(
            recorded.iter().any(|request| {
                request.starts_with("GET /handoff?")
                    && request.contains("agent=copilot-cli")
                    && request.contains("session_id=copilot-session")
            }),
            "{recorded:?}"
        );
    }

    /// Droid documents SessionStart stdout as context and parses a JSON
    /// stdout's `hookSpecificOutput.additionalContext`, so `--agent droid`
    /// fetches the handoff and prints Claude Code's envelope (#1240).
    #[tokio::test]
    async fn droid_session_start_prints_hook_specific_handoff_envelope() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "DROID-HANDOFF").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().join("data")),
            HookArgs {
                agent: "droid".into(),
                ..copilot_cli_hook_args("session-start", &base)
            },
            serde_json::json!({
                "session_id": "droid-session",
                "transcript_path": tmp.path().join("s.jsonl"),
                "cwd": tmp.path(),
                "permission_mode": "auto-low",
                "hook_event_name": "SessionStart",
                "source": "startup"
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
        assert_eq!(
            envelope,
            serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "SessionStart",
                    "additionalContext": "DROID-HANDOFF",
                }
            })
        );
        let mut recorded = Vec::new();
        while let Some(request) = first_request(&mut requests).await {
            recorded.push(request);
        }
        assert!(
            recorded.iter().any(|request| {
                request.starts_with("GET /handoff?")
                    && request.contains("agent=droid")
                    && request.contains("session_id=droid-session")
            }),
            "{recorded:?}"
        );
    }

    /// Muse injects SessionStart's `hookSpecificOutput.additionalContext` as
    /// developer context (verified offline on Muse Code 1.4.7), so `--agent
    /// muse` fetches the handoff for the payload's UUIDv7 session id and
    /// prints Claude Code's envelope.
    #[tokio::test]
    async fn muse_session_start_prints_hook_specific_handoff_envelope() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "MUSE-HANDOFF").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().join("data")),
            HookArgs {
                agent: "muse".into(),
                ..copilot_cli_hook_args("session-start", &base)
            },
            serde_json::json!({
                "cwd": tmp.path(),
                "hook_event_name": "SessionStart",
                "model": "muse-wonder-1.0",
                "model_provider": "meta",
                "permission_mode": "bypassPermissions",
                "session_id": "01a13669-dc61-7a72-b5ec-ad2f300ffd26",
                "source": "startup",
                "transcript_path": null
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
        assert_eq!(
            envelope,
            serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "SessionStart",
                    "additionalContext": "MUSE-HANDOFF",
                }
            })
        );
        let mut recorded = Vec::new();
        while let Some(request) = first_request(&mut requests).await {
            recorded.push(request);
        }
        assert!(
            recorded.iter().any(|request| {
                request.starts_with("GET /handoff?")
                    && request.contains("agent=muse")
                    && request.contains("session_id=01a13669-dc61-7a72-b5ec-ad2f300ffd26")
            }),
            "{recorded:?}"
        );
    }

    /// Muse adds SessionStart and UserPromptSubmit stdout to the turn as
    /// developer context, so with no handoff to deliver the hook prints
    /// nothing there, never `{}`. Control: its Stop still replies `{}`, and
    /// Droid's prompt hook still prints `{}`.
    #[tokio::test]
    async fn muse_context_events_print_nothing_without_a_handoff() {
        let run = |agent: &'static str, event: &'static str| async move {
            let tmp = tempfile::tempdir().unwrap();
            let (base, _requests) = serve_requests("404 Not Found", "").await;
            let mut stdout = Vec::new();
            run_with_payload(
                Some(tmp.path().join("data")),
                HookArgs {
                    agent: agent.into(),
                    ..copilot_cli_hook_args(event, &base)
                },
                serde_json::json!({
                    "cwd": tmp.path(),
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Please do the file steps.",
                    "session_id": "01a13669-dc61-7a72-b5ec-ad2f300ffd26",
                    "transcript_path": null,
                    "turn_id": "ccfe4a87-c654-49f5-b5e9-473015c7a90b"
                })
                .to_string(),
                &mut stdout,
                |_, _| Ok(()),
            )
            .await
            .unwrap();
            String::from_utf8(stdout).unwrap()
        };
        assert_eq!(run("muse", "user-prompt-submit").await, "");
        assert_eq!(run("muse", "session-start").await, "");
        assert_eq!(run("muse", "stop").await.trim(), "{}");
        assert_eq!(run("droid", "user-prompt-submit").await.trim(), "{}");
    }

    // ── `[briefing] inject_on_subagent_start` ─────────────────────────────

    fn subagent_start_payload(cwd: &Path) -> serde_json::Value {
        serde_json::json!({
            "session_id": "parent-session",
            "transcript_path": cwd.join("parent.jsonl"),
            "cwd": cwd,
            "hook_event_name": "SubagentStart",
            "agent_id": "agent-abc123",
            "agent_type": "Explore"
        })
    }

    async fn run_subagent_start(
        data_dir: &Path,
        args: HookArgs,
        payload: serde_json::Value,
    ) -> String {
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.to_path_buf()),
            args,
            payload.to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        String::from_utf8(stdout).unwrap()
    }

    async fn recorded_requests(
        requests: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    ) -> Vec<String> {
        let mut recorded = Vec::new();
        while let Some(request) = first_request(requests).await {
            recorded.push(request);
        }
        recorded
    }

    /// A repository that opted into `[briefing] inject_on_subagent_start`
    /// hands its subagents the project brief: the hook reads it from the
    /// read-only `/brief` route and prints the `SubagentStart` envelope the
    /// agent adds to the subagent's context. It never asks `/handoff`, whose
    /// fetch would claim the parent session's baton, and the event itself is
    /// still captured.
    #[tokio::test]
    async fn subagent_start_delivers_the_opted_in_brief() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let repo = repo_with_marker(
            tmp.path(),
            "repo",
            "[briefing]\ninject_on_subagent_start = true\nmax_chars = 6000\n",
        );
        let (base, mut requests) = serve_requests("200 OK", "SUBAGENT-BRIEF").await;

        let stdout = run_subagent_start(
            &data_dir,
            claude_args("subagent-start", &base),
            subagent_start_payload(&repo),
        )
        .await;

        let envelope: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
        assert_eq!(
            envelope,
            serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "SubagentStart",
                    "additionalContext": "SUBAGENT-BRIEF",
                }
            })
        );
        let recorded = recorded_requests(&mut requests).await;
        let brief = recorded
            .iter()
            .find(|request| request.starts_with("GET /brief?"))
            .unwrap_or_else(|| panic!("no brief fetch: {recorded:?}"));
        assert!(brief.contains("agent=claude-code"), "{brief}");
        assert!(brief.contains("&cwd="), "{brief}");
        assert!(brief.contains("&briefing=true"), "{brief}");
        assert!(brief.contains("&briefing_budget=6000"), "{brief}");
        assert!(
            !recorded
                .iter()
                .any(|request| request.starts_with("GET /handoff")),
            "a subagent start must never fetch the handoff: {recorded:?}"
        );
        let spooled = spooled_entries(&data_dir);
        assert_eq!(spooled.len(), 1, "the event is still captured");
        assert_eq!(
            query_param(&spooled[0].url, "event"),
            Some("subagent-start")
        );
    }

    /// Without the subagent opt-in nothing changes: no request, and the `{}`
    /// a subagent start always printed — also when the repository opted into
    /// the session-start brief only.
    #[tokio::test]
    async fn subagent_start_without_the_opt_in_prints_what_it_always_did() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "SUBAGENT-BRIEF").await;
        for (name, marker) in [
            ("unmarked", None),
            (
                "session-brief-only",
                Some("[briefing]\ninject_on_session_start = true\n"),
            ),
            (
                "opted-out",
                Some("[briefing]\ninject_on_subagent_start = false\n"),
            ),
        ] {
            let repo = match marker {
                Some(marker) => repo_with_marker(tmp.path(), name, marker),
                None => {
                    let repo = tmp.path().join(name);
                    std::fs::create_dir_all(&repo).unwrap();
                    repo
                }
            };
            let stdout = run_subagent_start(
                &tmp.path().join(format!("data-{name}")),
                claude_args("subagent-start", &base),
                subagent_start_payload(&repo),
            )
            .await;
            assert_eq!(stdout, "{}\n", "{name}");
        }
        let recorded = recorded_requests(&mut requests).await;
        assert!(recorded.is_empty(), "{recorded:?}");
    }

    /// An empty `/brief` body (nothing to brief) and a 404 (a server that
    /// predates the route) both leave the subagent with the `{}` it got
    /// before, and neither falls back to `/handoff`.
    #[tokio::test]
    async fn subagent_start_with_no_brief_prints_an_empty_reply() {
        for status in ["200 OK", "404 Not Found"] {
            let tmp = tempfile::tempdir().unwrap();
            let repo = repo_with_marker(
                tmp.path(),
                "repo",
                "[briefing]\ninject_on_subagent_start = true\n",
            );
            let (base, mut requests) = serve_requests(status, "").await;

            let stdout = run_subagent_start(
                &tmp.path().join("data"),
                claude_args("subagent-start", &base),
                subagent_start_payload(&repo),
            )
            .await;

            assert_eq!(stdout, "{}\n", "{status}");
            let recorded = recorded_requests(&mut requests).await;
            assert!(
                recorded
                    .iter()
                    .any(|request| request.starts_with("GET /brief?")),
                "{status}: {recorded:?}"
            );
            assert!(
                !recorded
                    .iter()
                    .any(|request| request.starts_with("GET /handoff")),
                "{status}: {recorded:?}"
            );
        }
    }

    /// Only the `claude-code` agent documents `SubagentStart` context. Another
    /// agent with the same marker asks for nothing and replies as before, and
    /// so does a Cursor payload arriving through the same hook settings, whose
    /// handling of the envelope is unverified.
    #[tokio::test]
    async fn subagent_brief_skips_agents_without_subagent_context() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = repo_with_marker(
            tmp.path(),
            "repo",
            "[briefing]\ninject_on_subagent_start = true\n",
        );
        let (base, mut requests) = serve_requests("200 OK", "SUBAGENT-BRIEF").await;

        let stdout = run_subagent_start(
            &tmp.path().join("data-codex"),
            codex_args("subagent-start", &base),
            subagent_start_payload(&repo),
        )
        .await;
        assert_eq!(stdout.trim(), "{}");

        let mut cursor = subagent_start_payload(&repo);
        cursor["cursor_version"] = "2.0.0".into();
        let stdout = run_subagent_start(
            &tmp.path().join("data-cursor"),
            claude_args("subagent-start", &base),
            cursor,
        )
        .await;
        assert_eq!(stdout.trim(), "{}");

        let recorded = recorded_requests(&mut requests).await;
        assert!(
            !recorded
                .iter()
                .any(|request| request.starts_with("GET /brief")),
            "{recorded:?}"
        );
    }

    // ── #992: per-repository server profiles ─────────────────────────────

    /// Register `name` in `data_dir` with a token and the given roots.
    fn register_profile(
        data_dir: &Path,
        name: &str,
        url: &str,
        roots: &[&Path],
        token: Option<&str>,
    ) {
        let roots: Vec<String> = roots
            .iter()
            .map(|r| r.to_string_lossy().into_owned())
            .collect();
        crate::server_profiles::add(
            data_dir,
            &ProfileName::parse(name).unwrap(),
            url,
            &roots,
            token,
        )
        .unwrap();
    }

    fn repo_with_marker(parent: &Path, name: &str, marker: &str) -> PathBuf {
        let repo = parent.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join(".ai-memory.toml"), marker).unwrap();
        repo
    }

    fn claude_args(event: &str, server_url: &str) -> HookArgs {
        let mut args = devin_hook_args(event);
        args.agent = "claude-code".into();
        args.server_url = server_url.into();
        args
    }

    async fn run_prompt(data_dir: &Path, args: HookArgs, cwd: &Path) -> Vec<u8> {
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.to_path_buf()),
            args,
            serde_json::json!({"session_id": "s", "cwd": cwd, "prompt": "hello"}).to_string(),
            &mut stdout,
            |_, _| panic!("a prompt must only spool"),
        )
        .await
        .unwrap();
        stdout
    }

    /// The Claude Code plugin passes an unset `server_url` option as "": the
    /// event must go to the install's configured server, never to a bare
    /// `/hook` path. A real flag value still wins.
    #[tokio::test]
    async fn empty_server_url_spools_to_the_configured_server() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(
            data_dir.join("config.toml"),
            "server_url = \"http://configured.example:4321\"\n",
        )
        .unwrap();
        // A process-level override outranks the file, exactly as in production.
        let expected = std::env::var("AI_MEMORY_SERVER_URL")
            .ok()
            .filter(|url| !url.trim().is_empty())
            .unwrap_or_else(|| "http://configured.example:4321".to_owned());

        run_prompt(&data_dir, claude_args("user-prompt-submit", ""), &work).await;
        run_prompt(
            &data_dir,
            claude_args("user-prompt-submit", "https://flag.example"),
            &work,
        )
        .await;

        let mut urls: Vec<String> = read_spooled_entries(&hook_spool::spool_dir(&data_dir))
            .into_iter()
            .map(|entry| entry.url)
            .collect();
        urls.sort();
        assert_eq!(urls.len(), 2, "{urls:?}");
        assert!(
            urls.iter()
                .any(|url| url.starts_with(&format!("{}/hook?", expected.trim_end_matches('/')))),
            "{urls:?}"
        );
        assert!(
            urls.iter()
                .any(|url| url.starts_with("https://flag.example/hook?")),
            "{urls:?}"
        );
    }

    /// The origin check reads the plugin marker and the settings files only
    /// through the injected lookup, so it is testable without process env.
    /// Adversarial: a plugin event with a settings hook for the same event is
    /// dropped; the same event without the origin (a settings-launched copy)
    /// is never dropped.
    #[test]
    fn plugin_copy_is_dropped_only_with_the_plugin_origin() {
        let tmp = tempfile::tempdir().unwrap();
        let claude = tmp.path().join("claude");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::write(
            claude.join("settings.json"),
            r#"{"hooks":{"UserPromptSubmit":[{"matcher":"","hooks":[{"type":"command","command":"/bin/ai-memory hook --event user-prompt-submit --agent claude-code --server-url http://h"}]}]}}"#,
        )
        .unwrap();
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let raw = serde_json::json!({"session_id": "s", "cwd": work, "prompt": "p"});
        let args = claude_args("user-prompt-submit", "http://h");
        let config_dir = claude.to_string_lossy().into_owned();
        let env = |origin: Option<&'static str>| {
            let config_dir = config_dir.clone();
            move |name: &str| match name {
                "CLAUDE_CONFIG_DIR" => Some(config_dir.clone()),
                super::super::plugin_origin::HOOK_ORIGIN_ENV => origin.map(str::to_owned),
                _ => None,
            }
        };

        assert!(is_dropped_plugin_copy(
            &args,
            &raw,
            env(Some("claude-code-plugin"))
        ));
        assert!(!is_dropped_plugin_copy(&args, &raw, env(None)));
        assert!(
            !is_dropped_plugin_copy(
                &claude_args("stop", "http://h"),
                &raw,
                env(Some("claude-code-plugin"))
            ),
            "no settings hook for stop: the plugin delivers it"
        );
    }

    /// Two repositories on one install deliver to two servers, each with its
    /// own token, and neither with the install's persisted one.
    #[tokio::test]
    async fn each_repository_spools_to_its_own_profile_with_its_own_token() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let work = tmp.path().join("work");
        let repo_a = repo_with_marker(&work, "a", "server = \"team-a\"\n");
        let repo_b = repo_with_marker(&work, "b", "workspace = \"b\"\nserver = \"team-b\"\n");
        register_profile(
            &data_dir,
            "team-a",
            "https://a.example",
            &[&repo_a],
            Some("tok-a"),
        );
        register_profile(
            &data_dir,
            "team-b",
            "https://b.example/",
            &[&repo_b],
            Some("tok-b"),
        );
        crate::config::store_hook_auth_token(&data_dir, "INSTALL-TOKEN").unwrap();

        run_prompt(
            &data_dir,
            claude_args("user-prompt-submit", "https://default.example"),
            &repo_a,
        )
        .await;
        run_prompt(
            &data_dir,
            claude_args("user-prompt-submit", "https://default.example"),
            &repo_b,
        )
        .await;

        let entries = read_spooled_entries(&hook_spool::spool_dir(&data_dir));
        assert_eq!(entries.len(), 2);
        assert!(
            entries[0].url.starts_with("https://a.example/hook?"),
            "{}",
            entries[0].url
        );
        assert_eq!(entries[0].token.as_deref(), Some("tok-a"));
        assert_eq!(entries[0].profile.as_deref(), Some("team-a"));
        assert!(
            entries[1].url.starts_with("https://b.example/hook?"),
            "{}",
            entries[1].url
        );
        assert_eq!(entries[1].token.as_deref(), Some("tok-b"));
        assert_eq!(entries[1].profile.as_deref(), Some("team-b"));
    }

    /// `--expected-profile` (#2122): a generated plugin that forwards a routed
    /// repository to the native hook passes the profile name it read from the
    /// marker. The native hook captures only when its own route resolution is
    /// exactly that profile, and emits nothing — no spool entry, no stdout —
    /// when the two diverge: a different profile, the install default, a
    /// refused profile, or a malformed name. The matching control proves the
    /// guard is not a blanket deny. Fails closed if the guard is removed
    /// (every divergent case would then deliver to some server).
    #[tokio::test]
    async fn expected_profile_captures_on_a_match_and_fails_closed_otherwise() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let work = tmp.path().join("work");
        let repo_a = repo_with_marker(&work, "a", "server = \"team-a\"\n");
        let repo_b = repo_with_marker(&work, "b", "server = \"team-b\"\n");
        let plain = repo_with_marker(&work, "plain", "workspace = \"w\"\n");
        let unknown = repo_with_marker(&work, "unknown", "server = \"nobody\"\n");
        register_profile(
            &data_dir,
            "team-a",
            "https://a.example",
            &[&repo_a],
            Some("tok-a"),
        );
        register_profile(
            &data_dir,
            "team-b",
            "https://b.example",
            &[&repo_b],
            Some("tok-b"),
        );
        crate::config::store_hook_auth_token(&data_dir, "INSTALL-TOKEN").unwrap();
        let spool = hook_spool::spool_dir(&data_dir);

        let expecting = |profile: &str| {
            let mut args = claude_args("user-prompt-submit", "https://default.example");
            args.expected_profile = Some(profile.to_string());
            args
        };

        // Control: the expected profile is exactly the one the marker resolves
        // to, so the event is captured to the profile's server with its token.
        let out = run_prompt(&data_dir, expecting("team-a"), &repo_a).await;
        assert_eq!(
            String::from_utf8_lossy(&out),
            "{}\n",
            "the empty success envelope, never a handoff"
        );
        let entries = read_spooled_entries(&spool);
        assert_eq!(entries.len(), 1, "a matching expected-profile captures");
        assert_eq!(entries[0].profile.as_deref(), Some("team-a"));
        assert_eq!(entries[0].token.as_deref(), Some("tok-a"));
        assert!(
            entries[0].url.starts_with("https://a.example/hook?"),
            "{}",
            entries[0].url
        );

        // Mismatch: the marker resolves to team-a, but team-b was expected.
        let out = run_prompt(&data_dir, expecting("team-b"), &repo_a).await;
        assert_eq!(
            String::from_utf8_lossy(&out),
            "{}\n",
            "the empty success envelope, never a handoff"
        );
        assert_eq!(
            read_spooled_entries(&spool).len(),
            1,
            "a mismatched profile name spools nothing"
        );

        // Install default: a repo with no `server` key resolves to the install
        // default, which is never the expected profile — do not fall back.
        let out = run_prompt(&data_dir, expecting("team-a"), &plain).await;
        assert_eq!(
            String::from_utf8_lossy(&out),
            "{}\n",
            "the empty success envelope, never a handoff"
        );
        assert_eq!(
            read_spooled_entries(&spool).len(),
            1,
            "the install default is not the expected profile"
        );

        // Refused: the marker selects an unregistered profile (Rejected route).
        let out = run_prompt(&data_dir, expecting("nobody"), &unknown).await;
        assert_eq!(
            String::from_utf8_lossy(&out),
            "{}\n",
            "the empty success envelope, never a handoff"
        );
        assert_eq!(
            read_spooled_entries(&spool).len(),
            1,
            "a refused profile route spools nothing"
        );

        // Malformed name can never equal a validated profile.
        let out = run_prompt(&data_dir, expecting("Bad/Name"), &repo_a).await;
        assert_eq!(
            String::from_utf8_lossy(&out),
            "{}\n",
            "the empty success envelope, never a handoff"
        );
        assert_eq!(
            read_spooled_entries(&spool).len(),
            1,
            "a malformed expected name captures nothing"
        );
    }

    /// Front door for Meta Muse Code's settings.json hooks (adversarial),
    /// with Muse Code 1.4.7 payload shapes: a prompt from a marked checkout
    /// is scoped by its marker, routed to the marker's server profile with
    /// the profile's token (never the install's), and keyed by the payload's
    /// UUIDv7 session id; a `read_file` of an ignored relative path from that
    /// checkout is dropped before the spool while a control path is kept;
    /// allowlist mode emits nothing from an unmarked checkout (printing
    /// nothing either), and the same prompt without allowlist is captured.
    #[tokio::test]
    async fn muse_hooks_honour_marker_scope_profiles_exclusions_and_allowlist() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let repo = repo_with_marker(
            tmp.path(),
            "repo",
            "workspace = \"mw\"\nproject = \"mp\"\nserver = \"team-a\"\n[capture]\nignore_paths = [\"secret/**\"]\n",
        );
        register_profile(
            &data_dir,
            "team-a",
            "https://a.example",
            &[&repo],
            Some("tok-a"),
        );
        crate::config::store_hook_auth_token(&data_dir, "INSTALL-TOKEN").unwrap();
        let session = "01a13669-dc61-7a72-b5ec-ad2f300ffd26";
        let muse = |event: &str| {
            let mut args = claude_args(event, "https://default.example");
            args.agent = "muse".into();
            args
        };
        let run = |args: HookArgs, payload: serde_json::Value| {
            let data_dir = data_dir.clone();
            async move {
                let mut stdout = Vec::new();
                run_with_payload(
                    Some(data_dir),
                    args,
                    payload.to_string(),
                    &mut stdout,
                    |_, _| panic!("a Muse event must only spool"),
                )
                .await
                .unwrap();
                stdout
            }
        };
        let prompt = |cwd: &Path| {
            serde_json::json!({
                "cwd": cwd,
                "hook_event_name": "UserPromptSubmit",
                "model": "muse-wonder-1.0",
                "model_provider": "meta",
                "permission_mode": "bypassPermissions",
                "prompt": "Please do the file steps.",
                "session_id": session,
                "transcript_path": null,
                "turn_id": "ccfe4a87-c654-49f5-b5e9-473015c7a90b"
            })
        };
        let read = |path: &str| {
            serde_json::json!({
                "cwd": repo,
                "hook_event_name": "PostToolUse",
                "session_id": session,
                "tool_input": {"path": path},
                "tool_name": "read_file",
                "tool_response": format!("Read text file `{path}`.\n1|SECRET-BODY"),
                "tool_use_id": "call_bc48188330cd",
                "transcript_path": null
            })
        };

        run(muse("user-prompt-submit"), prompt(&repo)).await;
        let spool = hook_spool::spool_dir(&data_dir);
        let entries = read_spooled_entries(&spool);
        assert_eq!(entries.len(), 1);
        let url = &entries[0].url;
        assert!(url.starts_with("https://a.example/hook?"), "{url}");
        assert_eq!(entries[0].token.as_deref(), Some("tok-a"));
        assert_eq!(query_param(url, "agent"), Some("muse"));
        assert_eq!(query_param(url, "workspace"), Some("mw"));
        assert_eq!(query_param(url, "project"), Some("mp"));
        let body: serde_json::Value = serde_json::from_str(&entries[0].body).unwrap();
        assert_eq!(body["session_id"], session);

        run(muse("post-tool-use"), read("secret/a.txt")).await;
        assert_eq!(
            read_spooled_entries(&spool).len(),
            1,
            "an ignored relative path is dropped before the spool"
        );
        run(muse("post-tool-use"), read("src/lib.rs")).await;
        assert_eq!(read_spooled_entries(&spool).len(), 2, "control path kept");

        let unmarked = tmp.path().join("unmarked");
        std::fs::create_dir_all(&unmarked).unwrap();
        let mut allowlist = muse("user-prompt-submit");
        allowlist.capture_mode = Some(crate::cli::CaptureModeArg::Allowlist);
        let stdout = run(allowlist, prompt(&unmarked)).await;
        assert!(stdout.is_empty(), "{:?}", String::from_utf8_lossy(&stdout));
        assert_eq!(read_spooled_entries(&spool).len(), 2, "allowlist drop");
        run(muse("user-prompt-submit"), prompt(&unmarked)).await;
        let entries = read_spooled_entries(&spool);
        assert_eq!(entries.len(), 3, "control: denylist captures it");
        assert!(
            entries[2].url.starts_with("https://default.example/hook?"),
            "{}",
            entries[2].url
        );
    }

    /// Backward compatibility: without a `server` key the install default is
    /// used exactly as before, and the spooled entry carries no profile.
    #[tokio::test]
    async fn a_repository_without_a_server_key_keeps_the_install_default() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let repo = repo_with_marker(tmp.path(), "repo", "workspace = \"w\"\n");
        register_profile(&data_dir, "team-a", "https://a.example", &[], Some("tok-a"));
        crate::config::store_hook_auth_token(&data_dir, "INSTALL-TOKEN").unwrap();

        run_prompt(
            &data_dir,
            claude_args("user-prompt-submit", "https://default.example"),
            &repo,
        )
        .await;

        let spool = hook_spool::spool_dir(&data_dir);
        let entries = read_spooled_entries(&spool);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].url.starts_with("https://default.example/hook?"));
        assert_eq!(entries[0].token.as_deref(), Some("INSTALL-TOKEN"));
        let raw = std::fs::read_dir(&spool)
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .next()
            .unwrap();
        assert!(!raw.contains("\"profile\""), "{raw}");
    }

    /// Every refusal emits nothing — no spool entry, no drainer — and
    /// `--check-capture` names the reason without a URL, path, or token.
    #[tokio::test]
    async fn a_selection_that_does_not_resolve_emits_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let inside = repo_with_marker(tmp.path(), "inside", "server = \"rooted\"\n");
        let outside = repo_with_marker(tmp.path(), "outside", "server = \"rooted\"\n");
        let unknown = repo_with_marker(tmp.path(), "unknown", "server = \"nobody\"\n");
        let tokenless = repo_with_marker(tmp.path(), "tokenless", "server = \"tokenless\"\n");
        let unrooted = repo_with_marker(tmp.path(), "unrooted", "server = \"unrooted\"\n");
        let bare = repo_with_marker(tmp.path(), "bare", "server = Bad/Name\n");
        register_profile(
            &data_dir,
            "rooted",
            "https://r.example",
            &[&inside],
            Some("tok-r"),
        );
        register_profile(
            &data_dir,
            "tokenless",
            "https://t.example",
            &[&tokenless],
            None,
        );
        register_profile(
            &data_dir,
            "unrooted",
            "https://u.example",
            &[],
            Some("tok-u"),
        );
        crate::config::store_hook_auth_token(&data_dir, "INSTALL-TOKEN").unwrap();

        for (cwd, resolution) in [
            (&outside, "rejected-outside-roots"),
            (&unknown, "rejected-unknown-profile"),
            (&tokenless, "rejected-no-token"),
            (&unrooted, "rejected-roots-required"),
            (&bare, "rejected-invalid-profile-name"),
            (&inside, "marker"),
        ] {
            let mut args = claude_args("user-prompt-submit", "https://default.example");
            args.check_capture = true;
            let stdout = run_prompt(&data_dir, args, cwd).await;
            let output: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
            assert_eq!(output["server_resolution"], resolution, "{}", cwd.display());
            assert_eq!(output["policy_admits_capture"], resolution == "marker");
            let printed = String::from_utf8(stdout).unwrap();
            for secret in ["tok-", "https://", &*tmp.path().to_string_lossy()] {
                assert!(!printed.contains(secret), "{printed}");
            }

            let spool = hook_spool::spool_dir(&data_dir);
            let before = hook_spool::spool_len(&spool);
            let mut stdout = Vec::new();
            run_with_payload(
                Some(data_dir.clone()),
                claude_args("session-end", "https://default.example"),
                serde_json::json!({"session_id": "s", "cwd": cwd}).to_string(),
                &mut stdout,
                |_, token| {
                    assert!(
                        resolution == "marker",
                        "a refused route must not spawn a drainer"
                    );
                    assert_eq!(
                        token,
                        Some("INSTALL-TOKEN"),
                        "the drain gets the install token for install-default retries, \
                         never the profile's"
                    );
                    Ok(())
                },
            )
            .await
            .unwrap();
            let spooled = hook_spool::spool_len(&spool) - before;
            assert_eq!(spooled, usize::from(resolution == "marker"), "{resolution}");
        }
    }

    /// An event whose payload has no cwd is routed by the hook process's own
    /// cwd, so a harness omitting the field cannot escape a routed tree.
    #[test]
    fn an_event_without_a_payload_cwd_routes_by_the_process_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let repo = repo_with_marker(tmp.path(), "repo", "server = \"team-b\"\n");
        register_profile(
            &data_dir,
            "team-b",
            "https://b.example",
            &[&repo],
            Some("tok-b"),
        );

        let routed = resolve_hook_route(&data_dir, None, || Some(repo.clone()));
        assert!(matches!(routed, HookRoute::Profile(ref p) if p.url == "https://b.example"));
        let refused = resolve_hook_route(&data_dir, None, || Some(repo.join("..")));
        assert!(matches!(refused, HookRoute::InstallDefault), "{refused:?}");
        let unknown = resolve_hook_route(&data_dir, None, || None);
        assert!(matches!(unknown, HookRoute::InstallDefault));
        let payload_wins =
            resolve_hook_route(&data_dir, Some(&tmp.path().to_string_lossy()), || {
                Some(repo.clone())
            });
        assert!(matches!(payload_wins, HookRoute::InstallDefault));
    }

    /// Kimi injects any UserPromptSubmit stdout into the turn verbatim, so a
    /// prompt dropped by allowlist mode must print nothing — not even `{}`.
    #[tokio::test]
    async fn an_allowlist_drop_prints_nothing_for_kimi_user_prompts() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let mut args = kimi_hook_args("user-prompt", &dead_server_url());
        args.capture_mode = Some(crate::cli::CaptureModeArg::Allowlist);
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            args,
            serde_json::json!({"session_id": "k", "cwd": tmp.path(), "prompt": "hi"}).to_string(),
            &mut stdout,
            |_, _| panic!("a dropped prompt spawns nothing"),
        )
        .await
        .unwrap();
        assert!(stdout.is_empty(), "{:?}", String::from_utf8_lossy(&stdout));
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)), 0);
    }

    /// The same for a prompt dropped because its profile was refused.
    #[tokio::test]
    async fn a_refused_route_prints_nothing_for_kimi_user_prompts() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let repo = repo_with_marker(tmp.path(), "repo", "server = \"nobody\"\n");
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            kimi_hook_args("user-prompt", &dead_server_url()),
            serde_json::json!({"session_id": "k", "cwd": repo, "prompt": "hi"}).to_string(),
            &mut stdout,
            |_, _| panic!("a refused route spawns nothing"),
        )
        .await
        .unwrap();
        assert!(stdout.is_empty(), "{:?}", String::from_utf8_lossy(&stdout));
        assert_eq!(hook_spool::spool_len(&hook_spool::spool_dir(&data_dir)), 0);
    }

    /// Session start fetches the handoff from the profile's server with the
    /// profile's token; the install-default server sees nothing at all.
    #[tokio::test]
    async fn session_start_handoff_comes_from_the_profile_server_only() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let (profile_base, mut profile_requests) = serve_requests("200 OK", "B-HANDOFF").await;
        let (default_base, mut default_requests) = serve_requests("200 OK", "A-HANDOFF").await;
        let repo = repo_with_marker(tmp.path(), "repo", "server = \"team-b\"\n");
        register_profile(&data_dir, "team-b", &profile_base, &[&repo], Some("tok-b"));
        crate::config::store_hook_auth_token(&data_dir, "INSTALL-TOKEN").unwrap();

        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            kiro_hook_args("session-start", &default_base),
            serde_json::json!({"session_id": "kiro-session", "cwd": repo}).to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"B-HANDOFF\n");
        let mut recorded = Vec::new();
        while let Some(request) = first_request(&mut profile_requests).await {
            recorded.push(request);
        }
        assert!(
            recorded.iter().any(|r| r.starts_with("GET /handoff?")
                && r.lines()
                    .any(|l| l.eq_ignore_ascii_case("authorization: Bearer tok-b"))),
            "{recorded:?}"
        );
        assert!(
            recorded.iter().all(|r| !r.contains("INSTALL-TOKEN")),
            "{recorded:?}"
        );
        assert_eq!(first_request(&mut default_requests).await, None);
    }

    /// Recording stub that accepts exactly one bearer. An authorised
    /// `/hook/batch` answers `{"accepted": n}`, an authorised per-event POST
    /// `202`, anything else `401`. Every request is recorded whole (head and
    /// body), so a test can see both who authenticated and what was delivered.
    async fn serve_token_gated(
        accepted_token: &'static str,
    ) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                // Read until the head is complete and the body has arrived:
                // a batch body can land in a second segment.
                let mut raw = Vec::new();
                let mut chunk = [0_u8; 8192];
                loop {
                    let read = stream.read(&mut chunk).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&raw);
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let expected = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if body.len() >= expected {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&raw).into_owned();
                let _ = tx.send(request.clone());
                let authorized = request.lines().any(|l| {
                    l.trim()
                        .eq_ignore_ascii_case(&format!("authorization: Bearer {accepted_token}"))
                });
                let is_batch = request
                    .lines()
                    .next()
                    .is_some_and(|l| l.contains("/hook/batch"));
                let (status, body) = if !authorized {
                    ("401 Unauthorized", "{\"error\":\"bad token\"}".to_string())
                } else if is_batch {
                    let payload = request.split("\r\n\r\n").nth(1).unwrap_or("");
                    let accepted = serde_json::from_str::<serde_json::Value>(payload)
                        .ok()
                        .and_then(|v| v.as_array().map(Vec::len))
                        .unwrap_or(0);
                    ("200 OK", format!("{{\"accepted\":{accepted}}}"))
                } else {
                    ("202 Accepted", "queued".to_string())
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        (format!("http://{addr}"), rx)
    }

    /// Everything a stub recorded, once no more requests arrive.
    async fn recorded(requests: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> Vec<String> {
        let mut all = Vec::new();
        while let Ok(Some(request)) =
            tokio::time::timeout(Duration::from_millis(250), requests.recv()).await
        {
            all.push(request);
        }
        all
    }

    /// The issue's first acceptance criterion at the wire: two repositories
    /// on one install, one routed to a profile and one not, spool into the
    /// same queue and are drained by one pass, and each server receives
    /// exactly its own event with exactly its own bearer. Server A accepts
    /// only the install token and server B only the profile's, so a
    /// misdelivered event or a swapped credential would be refused and
    /// counted as undelivered.
    #[tokio::test]
    async fn a_mixed_spool_drains_each_event_only_to_its_own_server() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let work = tmp.path().join("work");
        let (base_a, mut requests_a) = serve_token_gated("INSTALL-TOKEN").await;
        let (base_b, mut requests_b) = serve_token_gated("tok-b").await;
        let repo_a = repo_with_marker(&work, "a", "workspace = \"a\"\n");
        let repo_b = repo_with_marker(&work, "b", "workspace = \"b\"\nserver = \"team-b\"\n");
        register_profile(&data_dir, "team-b", &base_b, &[&repo_b], Some("tok-b"));
        crate::config::store_hook_auth_token(&data_dir, "INSTALL-TOKEN").unwrap();

        for (repo, sentinel) in [(&repo_a, "SENTINEL-A"), (&repo_b, "SENTINEL-B")] {
            let mut stdout = Vec::new();
            run_with_payload(
                Some(data_dir.clone()),
                claude_args("user-prompt-submit", &base_a),
                serde_json::json!({"session_id": "s", "cwd": repo, "prompt": sentinel}).to_string(),
                &mut stdout,
                |_, _| panic!("a prompt only spools"),
            )
            .await
            .unwrap();
        }
        let spool = hook_spool::spool_dir(&data_dir);
        assert_eq!(hook_spool::spool_len(&spool), 2);

        let result = hook_spool::drain_with_live_token(
            &spool,
            &data_dir,
            Duration::from_secs(5),
            Duration::from_millis(500),
            Some("INSTALL-TOKEN"),
            hook_spool::MaxAttempts::new(crate::config::DEFAULT_HOOK_SPOOL_MAX_ATTEMPTS),
        )
        .await;
        assert_eq!(result.sent, 2, "{result:?}");
        assert_eq!(hook_spool::spool_len(&spool), 0, "nothing left queued");

        let got_a = recorded(&mut requests_a).await;
        let got_b = recorded(&mut requests_b).await;
        assert_eq!(got_a.len(), 1, "server A saw {got_a:?}");
        assert_eq!(got_b.len(), 1, "server B saw {got_b:?}");
        let (a, b) = (&got_a[0], &got_b[0]);
        assert!(a.contains("SENTINEL-A") && !a.contains("SENTINEL-B"), "{a}");
        assert!(b.contains("SENTINEL-B") && !b.contains("SENTINEL-A"), "{b}");
        assert!(
            a.lines()
                .any(|l| l.eq_ignore_ascii_case("authorization: Bearer INSTALL-TOKEN"))
                && !a.contains("tok-b"),
            "{a}"
        );
        assert!(
            b.lines()
                .any(|l| l.eq_ignore_ascii_case("authorization: Bearer tok-b"))
                && !b.contains("INSTALL-TOKEN"),
            "{b}"
        );
    }

    #[tokio::test]
    async fn kimi_user_prompt_prints_the_handoff_body_verbatim() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "AMWS-HANDOFF-DELTA").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().to_path_buf()),
            kimi_hook_args("user-prompt", &base),
            serde_json::json!({
                "sessionId": "session_abc",
                "cwd": tmp.path(),
                "prompt": "hello"
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        // Kimi injects UserPromptSubmit stdout verbatim into the turn, so the
        // body must be the bare handoff — never a JSON envelope.
        assert_eq!(stdout, b"AMWS-HANDOFF-DELTA\n");
        let request = first_request(&mut requests).await.unwrap();
        assert!(request.starts_with("GET /handoff?"), "{request}");
        assert!(request.contains("agent=kimi-code"), "{request}");
        // The native session id rides along so the destructive fetch can link
        // the managed run to the kimi session.
        assert!(request.contains("session_id=session_abc"), "{request}");
    }

    #[tokio::test]
    async fn kimi_user_prompt_submit_stem_also_delivers_the_handoff() {
        // The default PosixNative/WindowsNative installs pass the script stem
        // (`--event user-prompt-submit`), not the legacy `user-prompt` token;
        // both must trigger delivery or the production path would print `{}`
        // and kimi would inject it as literal context.
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "AMWS-HANDOFF-DELTA").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().to_path_buf()),
            kimi_hook_args("user-prompt-submit", &base),
            serde_json::json!({"sessionId": "session_abc", "cwd": tmp.path(), "prompt": "hi"})
                .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"AMWS-HANDOFF-DELTA\n");
        let request = first_request(&mut requests).await.unwrap();
        assert!(request.starts_with("GET /handoff?"), "{request}");

        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("404 Not Found", "").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().to_path_buf()),
            kimi_hook_args("user-prompt-submit", &base),
            serde_json::json!({"sessionId": "session_abc", "cwd": tmp.path(), "prompt": "hi"})
                .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        let request = first_request(&mut requests).await.unwrap();
        assert!(request.starts_with("GET /handoff?"), "{request}");
        assert_eq!(stdout, b"");
    }

    #[tokio::test]
    async fn kimi_user_prompt_prints_nothing_when_no_handoff_is_pending() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("404 Not Found", "").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().to_path_buf()),
            kimi_hook_args("user-prompt", &base),
            serde_json::json!({"sessionId": "session_abc", "cwd": tmp.path(), "prompt": "hi"})
                .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        // The hook still attempted the fetch (a miss is indistinguishable
        // from an empty handoff server-side)...
        let request = first_request(&mut requests).await.unwrap();
        assert!(request.starts_with("GET /handoff?"), "{request}");
        // ...but stdout stays empty: kimi injects nothing, and a `{}`
        // envelope would show up as literal user-visible text.
        assert_eq!(stdout, b"");
    }

    #[tokio::test]
    async fn kimi_session_start_never_fetches_the_handoff() {
        let tmp = tempfile::tempdir().unwrap();
        // A handoff IS pending; kimi's SessionStart stdout is discarded, so
        // the hook must not consume it here (it is delivered on user-prompt).
        let (base, mut requests) = serve_requests("200 OK", "AMWS-HANDOFF-DELTA").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().to_path_buf()),
            kimi_hook_args("session-start", &base),
            serde_json::json!({"sessionId": "session_abc", "cwd": tmp.path()}).to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        // The session-start backlog drain may POST the spooled event, but no
        // request may touch /handoff.
        while let Some(request) = first_request(&mut requests).await {
            assert!(!request.starts_with("GET /handoff"), "{request}");
        }
    }

    #[tokio::test]
    async fn claude_user_prompt_does_not_fetch_the_handoff() {
        // The hook resolves markers against the live home, where a
        // contributor's own `~/.ai-memory.toml` applies to every cwd.
        if !ai_memory_test_support::running_with_empty_home() {
            return ai_memory_test_support::rerun_with_empty_home(concat!(
                module_path!(),
                "::claude_user_prompt_does_not_fetch_the_handoff"
            ));
        }
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "AMWS-HANDOFF-DELTA").await;
        let mut args = kimi_hook_args("user-prompt", &base);
        args.agent = "claude-code".into();
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().to_path_buf()),
            args,
            serde_json::json!({"session_id": "claude-session", "cwd": tmp.path()}).to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        // Claude keeps receiving the handoff on session-start; user-prompt
        // output stays the plain empty object and no fetch happens.
        assert_eq!(stdout, b"{}\n");
        while let Some(request) = first_request(&mut requests).await {
            assert!(!request.starts_with("GET /handoff"), "{request}");
        }
    }

    #[tokio::test]
    async fn claude_user_prompt_injects_a_deduplicated_inbox_notice_after_opt_in() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(
            repo.path().join(".ai-memory.toml"),
            "[messaging]\ninbox_notice_on_prompt = true\n",
        )
        .unwrap();
        let data = tempfile::tempdir().unwrap();
        let notice = "1 cross-project message waiting in default/app";
        let (base, mut requests) = serve_requests("200 OK", notice).await;
        let make_args = |server: &str| {
            let mut args = kimi_hook_args("user-prompt-submit", server);
            args.agent = "claude-code".into();
            args
        };
        let payload = serde_json::json!({
            "session_id": "claude-session",
            "cwd": repo.path(),
            "prompt": "check the inbox"
        })
        .to_string();

        let mut stdout = Vec::new();
        run_with_payload(
            Some(data.path().to_path_buf()),
            make_args(&base),
            payload.clone(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        let output = String::from_utf8_lossy(&stdout);
        let envelope: serde_json::Value =
            serde_json::from_str(output.trim_end()).expect("the notice is one JSON envelope");
        assert_eq!(
            envelope["hookSpecificOutput"]["additionalContext"], notice,
            "{envelope}"
        );
        let request = first_request(&mut requests).await.unwrap();
        assert!(request.starts_with("GET /handoff?"), "{request}");
        assert!(
            request.contains("agent=claude-code")
                && request.contains("inbox_only=1")
                && request.contains("handoff=0")
                && request.contains("recovery=0")
                && request.contains("profile_digest=0"),
            "{request}"
        );

        let mut stdout = Vec::new();
        run_with_payload(
            Some(data.path().to_path_buf()),
            make_args(&base),
            payload,
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(
            stdout, b"{}\n",
            "an unchanged count must stay quiet; got {stdout:?}"
        );
        let request = first_request(&mut requests).await.unwrap();
        assert!(request.starts_with("GET /handoff?"), "{request}");
    }

    /// A repository that turned handoff and recovery delivery off still gets
    /// the prompt inbox notice: the request carries each suppression flag
    /// once, so the server's `HandoffQuery` extractor accepts it instead of
    /// answering 400 (which the hook swallows as "no notice").
    #[tokio::test]
    async fn claude_user_prompt_inbox_notice_survives_delivery_opt_outs() {
        use ai_memory_hooks::router::HandoffQuery;
        use axum::extract::Query;

        let repo = tempfile::tempdir().unwrap();
        std::fs::write(
            repo.path().join(".ai-memory.toml"),
            "[messaging]\ninbox_notice_on_prompt = true\n\
             [handoff]\ndeliver_on_session_start = false\n\
             [recovery]\ndeliver_on_session_start = false\n",
        )
        .unwrap();
        let data = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "1 message waiting").await;
        let mut args = kimi_hook_args("user-prompt-submit", &base);
        args.agent = "claude-code".into();
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data.path().to_path_buf()),
            args,
            serde_json::json!({"session_id": "claude-session", "cwd": repo.path()}).to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        let request = first_request(&mut requests).await.unwrap();
        let target = request.split_whitespace().nth(1).unwrap();
        let uri: axum::http::Uri = target.parse().unwrap();
        let Query(query) = Query::<HandoffQuery>::try_from_uri(&uri)
            .unwrap_or_else(|e| panic!("the server would reject {target}: {e}"));
        assert_eq!(query.inbox_only.as_deref(), Some("1"), "{target}");
        assert_eq!(query.handoff.as_deref(), Some("0"), "{target}");
        assert_eq!(query.recovery.as_deref(), Some("0"), "{target}");
    }

    fn hermes_args(event: &str, server_url: &str) -> HookArgs {
        let mut args = kimi_hook_args(event, server_url);
        args.agent = "hermes".into();
        args
    }

    /// The stdin envelope Hermes gives every shell hook
    /// (`_payload_fields` in `agent/shell_hooks.py`, v0.22.2).
    fn hermes_payload(hook_event_name: &str, cwd: &Path, extra: serde_json::Value) -> String {
        serde_json::json!({
            "hook_event_name": hook_event_name,
            "tool_name": null,
            "tool_input": null,
            "session_id": "hermes-session",
            "cwd": cwd,
            "profile": "default",
            "extra": extra,
        })
        .to_string()
    }

    fn pre_llm_call_extra(is_first_turn: bool) -> serde_json::Value {
        serde_json::json!({
            "task_id": "task-1",
            "turn_id": "turn-1",
            "user_message": "refactor the parser",
            "conversation_history": [
                {"role": "user", "content": "HISTORY_SENTINEL"}
            ],
            "is_first_turn": is_first_turn,
            "model": "hermes-4",
            "platform": "cli",
            "sender_id": ""
        })
    }

    /// Run one Hermes hook with an injected environment, so a test never
    /// inherits a `TERMINAL_CWD` from the shell running the suite.
    async fn run_hermes(
        data_dir: &Path,
        args: HookArgs,
        payload: String,
        runtime_env: RuntimeEnv,
    ) -> Vec<u8> {
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.to_path_buf()),
            args,
            payload,
            &mut stdout,
            |_, _| Ok(()),
            None,
            runtime_env,
        )
        .await
        .unwrap();
        stdout
    }

    fn spooled_entries(data_dir: &Path) -> Vec<hook_spool::SpoolEntry> {
        let spool = hook_spool::spool_dir(data_dir);
        if spool.exists() {
            read_spooled_entries(&spool)
        } else {
            Vec::new()
        }
    }

    /// A `pre_llm_call` claims the handoff and prints the one shape Hermes
    /// adds to the turn: `{"context": "..."}`.
    #[tokio::test]
    async fn hermes_prompt_prints_the_handoff_as_context() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let (base, mut requests) = serve_requests("200 OK", "HERMES-HANDOFF").await;
        let stdout = run_hermes(
            &data_dir,
            hermes_args("user-prompt-submit", &base),
            hermes_payload("pre_llm_call", tmp.path(), pre_llm_call_extra(true)),
            RuntimeEnv::default(),
        )
        .await;

        assert_eq!(
            String::from_utf8(stdout).unwrap(),
            "{\"context\":\"HERMES-HANDOFF\"}\n"
        );
        let request = first_request(&mut requests).await.unwrap();
        assert!(request.starts_with("GET /handoff?"), "{request}");
        assert!(request.contains("agent=hermes"), "{request}");
        assert!(request.contains("session_id=hermes-session"), "{request}");

        // The prompt was captured too, without the conversation history.
        let entries = spooled_entries(&data_dir);
        assert_eq!(entries.len(), 1);
        assert!(
            entries[0]
                .url
                .contains("event=user-prompt-submit&agent=hermes")
        );
        let body: serde_json::Value = serde_json::from_str(&entries[0].body).unwrap();
        assert_eq!(body["prompt"], "refactor the parser");
        assert_eq!(body["session_id"], "hermes-session");
        assert!(
            !entries[0].body.contains("HISTORY_SENTINEL"),
            "{}",
            entries[0].body
        );
        assert!(!entries[0].body.contains("conversation_history"));
    }

    /// No pending handoff: `{}`, which Hermes reads as "no context", never a
    /// bare body or an empty `context`.
    #[tokio::test]
    async fn hermes_prompt_without_a_handoff_prints_an_empty_object() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("404 Not Found", "").await;
        let stdout = run_hermes(
            &tmp.path().join("data"),
            hermes_args("user-prompt-submit", &base),
            hermes_payload("pre_llm_call", tmp.path(), pre_llm_call_extra(true)),
            RuntimeEnv::default(),
        )
        .await;
        assert_eq!(stdout, b"{}\n");
        let request = first_request(&mut requests).await.unwrap();
        assert!(request.starts_with("GET /handoff?"), "{request}");
    }

    /// A resumed Hermes session has history, so `is_first_turn` is false. It
    /// still checks for a handoff produced by the harness that ran in between,
    /// but suppresses first-turn briefing and profile composition.
    #[tokio::test]
    async fn hermes_resumed_prompt_claims_a_handoff_without_startup_context() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let (base, mut requests) = serve_requests("200 OK", "HERMES-HANDOFF").await;
        write_briefing_marker(tmp.path());
        let stdout = run_hermes(
            &data_dir,
            hermes_args("user-prompt-submit", &base),
            hermes_payload("pre_llm_call", tmp.path(), pre_llm_call_extra(false)),
            RuntimeEnv::default(),
        )
        .await;
        assert_eq!(stdout, b"{\"context\":\"HERMES-HANDOFF\"}\n");
        let request = first_request(&mut requests).await.unwrap();
        assert!(request.starts_with("GET /handoff?"), "{request}");
        assert!(request.contains("session_id=hermes-session"), "{request}");
        assert!(request.contains("profile_digest=0"), "{request}");
        assert!(!request.contains("briefing"), "{request}");
    }

    /// `on_session_start` stdout is ignored, while the turn and session ends
    /// are not context channels. None may claim a handoff.
    #[tokio::test]
    async fn hermes_never_claims_the_handoff_outside_a_primary_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let (base, mut requests) = serve_requests("200 OK", "HERMES-HANDOFF").await;
        for (event, payload) in [
            (
                "session-start",
                hermes_payload(
                    "on_session_start",
                    tmp.path(),
                    serde_json::json!({"model": "hermes-4", "platform": "cli"}),
                ),
            ),
            (
                "stop",
                hermes_payload(
                    "on_session_end",
                    tmp.path(),
                    serde_json::json!({"completed": true, "turn_exit_reason": "done"}),
                ),
            ),
            (
                "session-end",
                hermes_payload(
                    "on_session_finalize",
                    tmp.path(),
                    serde_json::json!({"platform": "cli", "reason": "shutdown"}),
                ),
            ),
        ] {
            let stdout = run_hermes(
                &data_dir,
                hermes_args(event, &base),
                payload,
                RuntimeEnv::default(),
            )
            .await;
            assert_eq!(stdout, b"{}\n", "{event}");
        }
        // The session-start backlog drain may POST spooled events; none of
        // the requests may touch /handoff.
        while let Some(request) = first_request(&mut requests).await {
            assert!(!request.starts_with("GET /handoff"), "{request}");
        }
    }

    /// A `delegate_task` child runs as its own Hermes session with an empty
    /// history, so its first `pre_llm_call` reports `is_first_turn` too. It
    /// must not claim the handoff, and none of its lifecycle events may be
    /// stored as a session of its own.
    #[tokio::test]
    async fn hermes_delegated_child_lifecycle_is_neither_stored_nor_handed_off() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let (base, mut requests) = serve_requests("200 OK", "HERMES-HANDOFF").await;
        let mut first_turn = pre_llm_call_extra(true);
        first_turn["platform"] = "subagent".into();
        first_turn["user_message"] = "CHILD_GOAL_SENTINEL".into();
        let child = serde_json::json!({"model": "hermes-4", "platform": "subagent"});
        for (event, payload) in [
            (
                "user-prompt-submit",
                hermes_payload("pre_llm_call", tmp.path(), first_turn),
            ),
            (
                "session-start",
                hermes_payload("on_session_start", tmp.path(), child.clone()),
            ),
            (
                "stop",
                hermes_payload("on_session_end", tmp.path(), child.clone()),
            ),
            (
                "session-end",
                hermes_payload("on_session_finalize", tmp.path(), child),
            ),
        ] {
            let stdout = run_hermes(
                &data_dir,
                hermes_args(event, &base),
                payload,
                RuntimeEnv::default(),
            )
            .await;
            assert_eq!(stdout, b"{}\n", "{event}");
        }
        assert!(spooled_entries(&data_dir).is_empty());
        while let Some(request) = first_request(&mut requests).await {
            assert!(!request.starts_with("GET /handoff"), "{request}");
            assert!(!request.contains("CHILD_GOAL_SENTINEL"), "{request}");
        }
    }

    /// `on_session_finalize` after a gateway `/new` names both sessions; only
    /// the ending one may be closed.
    #[tokio::test]
    async fn hermes_finalize_spools_the_ending_session_only() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let payload = serde_json::json!({
            "hook_event_name": "on_session_finalize",
            "tool_name": null,
            "tool_input": null,
            "session_id": "old-session",
            "cwd": tmp.path(),
            "profile": "default",
            "extra": {
                "platform": "telegram",
                "reason": "new_session",
                "old_session_id": "old-session",
                "new_session_id": "new-session"
            }
        })
        .to_string();
        let stdout = run_hermes(
            &data_dir,
            hermes_args("session-end", &dead_server_url()),
            payload,
            RuntimeEnv::default(),
        )
        .await;
        assert_eq!(stdout, b"{}\n");
        let entries = spooled_entries(&data_dir);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].url.contains("event=session-end&agent=hermes"));
        let body: serde_json::Value = serde_json::from_str(&entries[0].body).unwrap();
        assert_eq!(body["session_id"], "old-session");
        assert_eq!(body["reason"], "new_session");
        assert!(
            !entries[0].body.contains("new-session"),
            "{}",
            entries[0].body
        );
    }

    #[test]
    fn hermes_terminal_cwd_takes_only_an_existing_absolute_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file.txt");
        std::fs::write(&file, "x").unwrap();
        let dir = tmp.path().to_str().unwrap();
        let env = |value: &str| RuntimeEnv::with_process_env_for_tests(&[("TERMINAL_CWD", value)]);
        let cwd = |env: &RuntimeEnv| hermes_terminal_cwd(env, Some("work"));
        assert_eq!(cwd(&env(dir)).as_deref(), Some(dir));
        assert_eq!(cwd(&env("relative/dir")), None);
        assert_eq!(
            cwd(&env(&tmp.path().join("missing").to_string_lossy())),
            None
        );
        assert_eq!(cwd(&env(&file.to_string_lossy())), None);
        assert_eq!(cwd(&RuntimeEnv::default()), None);
        // Outside a gateway one process serves one profile, so its variable
        // holds whatever profile fired, named or not.
        assert_eq!(hermes_terminal_cwd(&env(dir), None).as_deref(), Some(dir));
    }

    /// A multiplexing gateway exports the default profile's `terminal.cwd`
    /// to every hook, whichever profile fired it. Only the default profile's
    /// events may use it there.
    #[test]
    fn hermes_gateway_terminal_cwd_belongs_to_the_default_profile_only() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_str().unwrap();
        let gateway = RuntimeEnv::with_process_env_for_tests(&[
            ("TERMINAL_CWD", dir),
            ("_HERMES_GATEWAY", "1"),
        ]);
        assert_eq!(
            hermes_terminal_cwd(&gateway, Some("default")).as_deref(),
            Some(dir)
        );
        assert_eq!(hermes_terminal_cwd(&gateway, Some("work")), None);
        assert_eq!(hermes_terminal_cwd(&gateway, Some("custom")), None);
        assert_eq!(hermes_terminal_cwd(&gateway, None), None);
        let other_marker = RuntimeEnv::with_process_env_for_tests(&[
            ("TERMINAL_CWD", dir),
            ("_HERMES_GATEWAY", "0"),
        ]);
        assert_eq!(
            hermes_terminal_cwd(&other_marker, Some("work")).as_deref(),
            Some(dir)
        );
    }

    /// A gateway reports its own process cwd (here an unmarked home); the
    /// session's project arrives as `TERMINAL_CWD`. Under allowlist mode the
    /// prompt is captured only because that variable selected the marked
    /// repository, and the body's cwd says so.
    #[tokio::test]
    async fn hermes_terminal_cwd_routes_lifecycle_events() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let repo = repo_with_marker(
            tmp.path(),
            "some-repo",
            "workspace = \"w\"\nproject = \"some-repo\"\n",
        );
        let repo_str = repo.to_str().unwrap();
        let args = || {
            let mut args = hermes_args("user-prompt-submit", &dead_server_url());
            args.capture_mode = Some(crate::cli::CaptureModeArg::Allowlist);
            args
        };

        let data_dir = tmp.path().join("data-routed");
        run_hermes(
            &data_dir,
            args(),
            hermes_payload("pre_llm_call", &home, pre_llm_call_extra(false)),
            RuntimeEnv::with_process_env_for_tests(&[("TERMINAL_CWD", repo_str)]),
        )
        .await;
        let entries = spooled_entries(&data_dir);
        assert_eq!(entries.len(), 1);
        assert_eq!(query_param(&entries[0].url, "project"), Some("some-repo"));
        let body: serde_json::Value = serde_json::from_str(&entries[0].body).unwrap();
        assert_eq!(body["cwd"], repo_str);

        // Controls: no variable, or one that names nothing usable, leaves the
        // unmarked process cwd in charge, which allowlist mode drops.
        for (name, env) in [
            ("unset", RuntimeEnv::default()),
            (
                "relative",
                RuntimeEnv::with_process_env_for_tests(&[("TERMINAL_CWD", "some-repo")]),
            ),
            (
                "missing",
                RuntimeEnv::with_process_env_for_tests(&[(
                    "TERMINAL_CWD",
                    &tmp.path().join("gone").to_string_lossy(),
                )]),
            ),
        ] {
            let data_dir = tmp.path().join(format!("data-{name}"));
            run_hermes(
                &data_dir,
                args(),
                hermes_payload("pre_llm_call", &home, pre_llm_call_extra(false)),
                env,
            )
            .await;
            assert!(spooled_entries(&data_dir).is_empty(), "{name}");
        }
    }

    /// In a multiplexing gateway the variable is the default profile's, so an
    /// event another profile fired keeps the gateway's own cwd, which
    /// allowlist mode drops, while the default profile's event is routed.
    #[tokio::test]
    async fn hermes_gateway_terminal_cwd_routes_only_the_default_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let repo = repo_with_marker(tmp.path(), "default-repo", "project = \"default-repo\"\n");
        let gateway = RuntimeEnv::with_process_env_for_tests(&[
            ("TERMINAL_CWD", repo.to_str().unwrap()),
            ("_HERMES_GATEWAY", "1"),
        ]);
        let payload = |profile: &str| {
            let mut payload: serde_json::Value = serde_json::from_str(&hermes_payload(
                "pre_llm_call",
                &home,
                pre_llm_call_extra(false),
            ))
            .unwrap();
            payload["profile"] = profile.into();
            payload.to_string()
        };
        let args = || {
            let mut args = hermes_args("user-prompt-submit", &dead_server_url());
            args.capture_mode = Some(crate::cli::CaptureModeArg::Allowlist);
            args
        };
        for (profile, spooled) in [("default", 1), ("work", 0)] {
            let data_dir = tmp.path().join(format!("data-{profile}"));
            run_hermes(&data_dir, args(), payload(profile), gateway.clone()).await;
            let entries = spooled_entries(&data_dir);
            assert_eq!(entries.len(), spooled, "{profile}");
            if let Some(entry) = entries.first() {
                assert_eq!(query_param(&entry.url, "project"), Some("default-repo"));
            }
        }
    }

    /// Record sessions in a Hermes home's `state.db`, as its gateway does.
    fn record_hermes_sessions(home: &Path, sessions: &[(&str, Option<&Path>)]) {
        std::fs::create_dir_all(home).unwrap();
        let db = rusqlite::Connection::open(home.join("state.db")).unwrap();
        db.execute_batch("CREATE TABLE sessions (id TEXT PRIMARY KEY, cwd TEXT)")
            .unwrap();
        for (id, cwd) in sessions {
            db.execute(
                "INSERT INTO sessions VALUES (?1, ?2)",
                rusqlite::params![id, cwd.map(|cwd| cwd.to_str().unwrap())],
            )
            .unwrap();
        }
    }

    /// Sessions of one gateway share its process cwd and its `TERMINAL_CWD`.
    /// Each routes by the directory Hermes recorded for it; one with none (a
    /// messaging chat) or one Hermes does not know keeps the old route, and
    /// outside a gateway the store is not read (#2827).
    #[tokio::test]
    async fn hermes_gateway_sessions_route_by_their_recorded_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let hermes_home = tmp.path().join("hermes-home");
        let repo =
            |name: &str| repo_with_marker(tmp.path(), name, &format!("project = \"{name}\"\n"));
        let (alpha, beta, fallback) = (repo("alpha"), repo("beta"), repo("fallback"));
        record_hermes_sessions(
            &hermes_home,
            &[
                ("in-alpha", Some(&alpha)),
                ("in-beta", Some(&beta)),
                ("chat", None),
            ],
        );
        record_hermes_sessions(
            &hermes_home.join("profiles").join("work"),
            &[("work-session", Some(&beta))],
        );
        let env = |gateway: &str| {
            RuntimeEnv::with_process_env_for_tests(&[
                ("HERMES_HOME", hermes_home.to_str().unwrap()),
                ("TERMINAL_CWD", fallback.to_str().unwrap()),
                ("_HERMES_GATEWAY", gateway),
            ])
        };
        for (session, profile, gateway, project) in [
            ("in-alpha", "default", "1", "alpha"),
            ("in-beta", "default", "1", "beta"),
            ("chat", "default", "1", "fallback"),
            ("unknown", "default", "1", "fallback"),
            // Another profile's session is not looked up in this one's store.
            ("work-session", "default", "1", "fallback"),
            ("work-session", "work", "1", "beta"),
            ("in-alpha", "default", "0", "fallback"),
        ] {
            let name = format!("{session}-{profile}-{gateway}");
            let mut payload: serde_json::Value = serde_json::from_str(&hermes_payload(
                "pre_llm_call",
                &hermes_home,
                pre_llm_call_extra(false),
            ))
            .unwrap();
            payload["session_id"] = session.into();
            payload["profile"] = profile.into();
            let data_dir = tmp.path().join(format!("data-{name}"));
            run_hermes(
                &data_dir,
                hermes_args("user-prompt-submit", &dead_server_url()),
                payload.to_string(),
                env(gateway),
            )
            .await;
            let entries = spooled_entries(&data_dir);
            assert_eq!(entries.len(), 1, "{name}");
            assert_eq!(
                query_param(&entries[0].url, "project"),
                Some(project),
                "{name}"
            );
            let body: serde_json::Value = serde_json::from_str(&entries[0].body).unwrap();
            assert_eq!(
                body["cwd"],
                tmp.path().join(project).to_str().unwrap(),
                "{name}"
            );
        }
    }

    /// A gateway `/new` names both sessions; the end belongs to the old one,
    /// so it routes to the old one's project.
    #[tokio::test]
    async fn hermes_gateway_reset_ends_the_old_session_in_its_own_project() {
        let tmp = tempfile::tempdir().unwrap();
        let hermes_home = tmp.path().join("hermes-home");
        let old = repo_with_marker(tmp.path(), "old-repo", "project = \"old-repo\"\n");
        let new = repo_with_marker(tmp.path(), "new-repo", "project = \"new-repo\"\n");
        record_hermes_sessions(
            &hermes_home,
            &[("old-session", Some(&old)), ("new-session", Some(&new))],
        );
        let mut payload: serde_json::Value = serde_json::from_str(&hermes_payload(
            "on_session_finalize",
            &hermes_home,
            serde_json::json!({
                "old_session_id": "old-session",
                "new_session_id": "new-session",
                "reason": "new_session",
                "platform": "telegram"
            }),
        ))
        .unwrap();
        payload["session_id"] = "new-session".into();
        let data_dir = tmp.path().join("data");
        run_hermes(
            &data_dir,
            hermes_args("session-end", &dead_server_url()),
            payload.to_string(),
            RuntimeEnv::with_process_env_for_tests(&[
                ("HERMES_HOME", hermes_home.to_str().unwrap()),
                ("_HERMES_GATEWAY", "1"),
            ]),
        )
        .await;
        let entries = spooled_entries(&data_dir);
        assert_eq!(entries.len(), 1);
        assert_eq!(query_param(&entries[0].url, "project"), Some("old-repo"));
    }

    /// Adversarial: the recorded directory selects a checkout, so that
    /// checkout's exclusions, allowlist marker and server profile govern the
    /// event exactly as if the session had reported it.
    #[tokio::test]
    async fn hermes_recorded_directory_applies_the_selected_checkout_policy() {
        let tmp = tempfile::tempdir().unwrap();
        let hermes_home = tmp.path().join("hermes-home");
        let guarded = repo_with_marker(
            tmp.path(),
            "guarded",
            "project = \"guarded\"\n[capture]\nignore_paths = [\"secret/**\"]\n",
        );
        let routed_away = repo_with_marker(tmp.path(), "routed", "server = \"nobody\"\n");
        let unmarked = tmp.path().join("unmarked");
        std::fs::create_dir_all(&unmarked).unwrap();
        record_hermes_sessions(
            &hermes_home,
            &[
                ("guarded", Some(&guarded)),
                ("routed", Some(&routed_away)),
                ("unmarked", Some(&unmarked)),
            ],
        );
        // The route a refused session must not fall back to.
        let open = repo_with_marker(tmp.path(), "open", "project = \"open\"\n");
        for (name, session, path, spooled) in [
            ("excluded read", "guarded", "secret/token.txt", 0),
            ("public read", "guarded", "README.md", 1),
            ("refused profile", "routed", "README.md", 0),
            ("no marker under allowlist", "unmarked", "README.md", 0),
        ] {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            let mut args = hermes_args("post-tool-use", &dead_server_url());
            args.capture_mode = Some(crate::cli::CaptureModeArg::Allowlist);
            run_hermes(
                &data_dir,
                args,
                serde_json::json!({
                    "hook_event_name": "post_tool_call",
                    "tool_name": "read_file",
                    "tool_input": {"path": path},
                    "session_id": session,
                    "cwd": hermes_home,
                    "profile": "default",
                    "extra": {"tool_call_id": "call-1", "status": "ok", "result": "SENTINEL"}
                })
                .to_string(),
                RuntimeEnv::with_process_env_for_tests(&[
                    ("HERMES_HOME", hermes_home.to_str().unwrap()),
                    ("TERMINAL_CWD", open.to_str().unwrap()),
                    ("_HERMES_GATEWAY", "1"),
                ]),
            )
            .await;
            assert_eq!(spooled_entries(&data_dir).len(), spooled, "{name}");
        }
    }

    /// A Hermes home with one named profile carrying its own marker.
    fn hermes_root_with_profile_marker(parent: &Path, profile: &str, marker: &str) -> PathBuf {
        let root = parent.join("hermes-root");
        repo_with_marker(&root.join("profiles"), profile, marker);
        root
    }

    #[test]
    fn hermes_profile_marker_cwd_takes_only_a_marked_named_profile_in_a_gateway() {
        let tmp = tempfile::tempdir().unwrap();
        let root = hermes_root_with_profile_marker(tmp.path(), "sc-seo", "project = \"p\"\n");
        std::fs::create_dir_all(root.join("profiles").join("unmarked")).unwrap();
        let profile_dir = root.join("profiles").join("sc-seo");
        let root_str = root.to_str().unwrap();
        let gateway = RuntimeEnv::with_process_env_for_tests(&[
            ("HERMES_HOME", root_str),
            ("_HERMES_GATEWAY", "1"),
        ]);
        assert_eq!(
            hermes_profile_marker_cwd(&gateway, Some("sc-seo")).as_deref(),
            profile_dir.to_str()
        );
        assert_eq!(hermes_profile_marker_cwd(&gateway, Some("unmarked")), None);
        assert_eq!(hermes_profile_marker_cwd(&gateway, Some("missing")), None);
        assert_eq!(hermes_profile_marker_cwd(&gateway, None), None);
        // The default profile's directory is the root; its route is `TERMINAL_CWD`.
        std::fs::write(root.join(".ai-memory.toml"), "project = \"root\"\n").unwrap();
        assert_eq!(hermes_profile_marker_cwd(&gateway, Some("default")), None);
        // Outside a gateway the process cwd and `TERMINAL_CWD` are the session's own.
        let standalone_cli = RuntimeEnv::with_process_env_for_tests(&[("HERMES_HOME", root_str)]);
        assert_eq!(
            hermes_profile_marker_cwd(&standalone_cli, Some("sc-seo")),
            None
        );
        // A standalone gateway of the profile runs with its directory as HERMES_HOME.
        let own_gateway = RuntimeEnv::with_process_env_for_tests(&[
            ("HERMES_HOME", profile_dir.to_str().unwrap()),
            ("_HERMES_GATEWAY", "1"),
        ]);
        assert_eq!(
            hermes_profile_marker_cwd(&own_gateway, Some("sc-seo")).as_deref(),
            profile_dir.to_str()
        );
    }

    /// Adversarial: the profile name arrives in the payload, so a name that is
    /// not a Hermes profile id never becomes a path, even when a marker waits
    /// where it would lead.
    #[test]
    fn hermes_profile_marker_cwd_refuses_a_name_that_is_not_a_profile_id() {
        let tmp = tempfile::tempdir().unwrap();
        let root = hermes_root_with_profile_marker(tmp.path(), "sc-seo", "project = \"p\"\n");
        repo_with_marker(&root, "escape", "project = \"escape\"\n");
        repo_with_marker(&root.join("profiles"), "Upper", "project = \"upper\"\n");
        let gateway = RuntimeEnv::with_process_env_for_tests(&[
            ("HERMES_HOME", root.to_str().unwrap()),
            ("_HERMES_GATEWAY", "1"),
        ]);
        for name in ["../escape", "sc-seo/..", "Upper", "", "-lead", "a/b"] {
            assert_eq!(
                hermes_profile_marker_cwd(&gateway, Some(name)),
                None,
                "{name}"
            );
        }
        assert!(crate::commands::path_util::is_hermes_profile_id(
            &"a".repeat(64)
        ));
        assert!(!crate::commands::path_util::is_hermes_profile_id(
            &"a".repeat(65)
        ));
        // Control: the valid id still routes.
        assert!(hermes_profile_marker_cwd(&gateway, Some("sc-seo")).is_some());
    }

    /// A multiplexing gateway reports its own cwd (here an unmarked home) for
    /// every profile. A named profile whose Hermes home carries a marker is
    /// routed there under allowlist mode; an unmarked profile keeps the
    /// gateway cwd, which allowlist mode drops.
    #[tokio::test]
    async fn hermes_gateway_profile_routes_by_its_own_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let root = hermes_root_with_profile_marker(
            tmp.path(),
            "sc-seo",
            "workspace = \"w\"\nproject = \"smart-compost\"\n",
        );
        std::fs::create_dir_all(root.join("profiles").join("sc-unmarked")).unwrap();
        let gateway = RuntimeEnv::with_process_env_for_tests(&[
            ("HERMES_HOME", root.to_str().unwrap()),
            ("_HERMES_GATEWAY", "1"),
        ]);
        let payload = |profile: &str| {
            let mut payload: serde_json::Value = serde_json::from_str(&hermes_payload(
                "pre_llm_call",
                &home,
                pre_llm_call_extra(false),
            ))
            .unwrap();
            payload["profile"] = profile.into();
            payload.to_string()
        };
        let args = || {
            let mut args = hermes_args("user-prompt-submit", &dead_server_url());
            args.capture_mode = Some(crate::cli::CaptureModeArg::Allowlist);
            args
        };
        for (profile, spooled) in [("sc-seo", 1), ("sc-unmarked", 0)] {
            let data_dir = tmp.path().join(format!("data-{profile}"));
            run_hermes(&data_dir, args(), payload(profile), gateway.clone()).await;
            let entries = spooled_entries(&data_dir);
            assert_eq!(entries.len(), spooled, "{profile}");
            if let Some(entry) = entries.first() {
                assert_eq!(query_param(&entry.url, "project"), Some("smart-compost"));
                let body: serde_json::Value = serde_json::from_str(&entry.body).unwrap();
                assert_eq!(
                    body["cwd"],
                    root.join("profiles").join(profile).to_str().unwrap()
                );
            }
        }
    }

    /// Adversarial: a profile marker selects where the event lands, so its
    /// exclusions and server profile govern it, as a checkout's do. An
    /// excluded relative read is never spooled and an unregistered server
    /// profile drops the event; a public read is the control.
    #[tokio::test]
    async fn hermes_gateway_profile_marker_applies_its_capture_policy() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let root = hermes_root_with_profile_marker(
            tmp.path(),
            "guarded",
            "project = \"guarded\"\n[capture]\nignore_paths = [\"secret/**\"]\n",
        );
        repo_with_marker(&root.join("profiles"), "routed", "server = \"nobody\"\n");
        let gateway = RuntimeEnv::with_process_env_for_tests(&[
            ("HERMES_HOME", root.to_str().unwrap()),
            ("_HERMES_GATEWAY", "1"),
        ]);
        let read = |profile: &str, path: &str| {
            serde_json::json!({
                "hook_event_name": "post_tool_call",
                "tool_name": "read_file",
                "tool_input": {"path": path},
                "session_id": "hermes-session",
                "cwd": home,
                "profile": profile,
                "extra": {"tool_call_id": "call-1", "status": "ok", "result": "SENTINEL_CONTENT"}
            })
            .to_string()
        };
        for (name, profile, path, spooled) in [
            ("excluded read", "guarded", "secret/token.txt", 0),
            ("public read", "guarded", "README.md", 1),
            ("refused profile", "routed", "README.md", 0),
        ] {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            run_hermes(
                &data_dir,
                hermes_args("post-tool-use", &dead_server_url()),
                read(profile, path),
                gateway.clone(),
            )
            .await;
            let entries = spooled_entries(&data_dir);
            assert_eq!(entries.len(), spooled, "{name}");
            assert!(
                entries.iter().all(|e| !e.body.contains("secret/token")),
                "{name}"
            );
        }
    }

    /// Adversarial: `TERMINAL_CWD` selects a checkout, so that checkout's
    /// exclusions and server profile apply to what lands there. A relative
    /// read of an excluded path is dropped before the spool, a public read is
    /// kept, and a marker naming an unregistered server profile drops the
    /// event instead of delivering it to the install default.
    #[tokio::test]
    async fn hermes_terminal_cwd_applies_the_selected_checkout_policy() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let guarded = repo_with_marker(
            tmp.path(),
            "guarded",
            "project = \"guarded\"\n[capture]\nignore_paths = [\"secret/**\"]\n",
        );
        let routed_away = repo_with_marker(tmp.path(), "routed", "server = \"nobody\"\n");
        let read = |path: &str| {
            serde_json::json!({
                "hook_event_name": "post_tool_call",
                "tool_name": "read_file",
                "tool_input": {"path": path},
                "session_id": "hermes-session",
                "cwd": home,
                "extra": {"tool_call_id": "call-1", "status": "ok", "result": "SENTINEL_CONTENT"}
            })
            .to_string()
        };
        let env = |dir: &Path| {
            RuntimeEnv::with_process_env_for_tests(&[("TERMINAL_CWD", dir.to_str().unwrap())])
        };
        for (name, dir, path, spooled) in [
            ("excluded read", &guarded, "secret/token.txt", 0),
            ("public read", &guarded, "README.md", 1),
            ("refused profile", &routed_away, "README.md", 0),
        ] {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            run_hermes(
                &data_dir,
                hermes_args("post-tool-use", &dead_server_url()),
                read(path),
                env(dir),
            )
            .await;
            let entries = spooled_entries(&data_dir);
            assert_eq!(entries.len(), spooled, "{name}");
            assert!(
                entries.iter().all(|e| !e.body.contains("secret/token")),
                "{name}"
            );
        }
    }

    /// Tool events fall back to `TERMINAL_CWD` when their own locations prove
    /// nothing, and an absolute location in another checkout still wins
    /// (#1199).
    #[tokio::test]
    async fn hermes_tool_events_prefer_their_locations_then_terminal_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let session_repo =
            repo_with_marker(tmp.path(), "session-repo", "project = \"session-repo\"\n");
        let other_repo = repo_with_marker(tmp.path(), "other-repo", "project = \"other-repo\"\n");
        let env = RuntimeEnv::with_process_env_for_tests(&[(
            "TERMINAL_CWD",
            session_repo.to_str().unwrap(),
        )]);
        let tool = |input: serde_json::Value| {
            serde_json::json!({
                "hook_event_name": "post_tool_call",
                "tool_name": "terminal",
                "tool_input": input,
                "session_id": "hermes-session",
                "cwd": home,
                "extra": {"tool_call_id": "call-1", "status": "ok", "result": "ok"}
            })
            .to_string()
        };
        let args = || {
            let mut args = hermes_args("post-tool-use", &dead_server_url());
            args.capture_mode = Some(crate::cli::CaptureModeArg::Allowlist);
            args
        };

        for (name, input, project) in [
            (
                "no location",
                serde_json::json!({"command": "ls"}),
                "session-repo",
            ),
            (
                "other workdir",
                serde_json::json!({"command": "ls", "workdir": other_repo}),
                "other-repo",
            ),
        ] {
            let data_dir = tmp.path().join(format!("data-{}", name.replace(' ', "-")));
            run_hermes(&data_dir, args(), tool(input), env.clone()).await;
            let entries = spooled_entries(&data_dir);
            assert_eq!(entries.len(), 1, "{name}");
            assert_eq!(
                query_param(&entries[0].url, "project"),
                Some(project),
                "{name}"
            );
        }
    }

    fn write_briefing_marker(dir: &Path) {
        std::fs::write(
            dir.join(".ai-memory.toml"),
            "[briefing]\ninject_on_session_start = true\nmax_chars = 6000\n",
        )
        .unwrap();
    }

    #[tokio::test]
    async fn kimi_user_prompt_briefing_only_on_first_prompt_of_session() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let cwd = tmp.path().join("repo");
        std::fs::create_dir(&cwd).unwrap();
        write_briefing_marker(&cwd);
        let (base, mut requests) = serve_requests("200 OK", "AMWS-HANDOFF-DELTA").await;
        let payload = serde_json::json!({
            "sessionId": "session_abc",
            "cwd": cwd,
            "prompt": "hi"
        })
        .to_string();

        // First prompt of the session: the briefing params ride along so the
        // server appends the compiled project brief (kimi cannot receive it
        // on SessionStart — that hook's stdout is discarded).
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            kimi_hook_args("user-prompt-submit", &base),
            payload.clone(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"AMWS-HANDOFF-DELTA\n");
        let first = first_request(&mut requests).await.unwrap();
        assert!(first.starts_with("GET /handoff?"), "{first}");
        assert!(first.contains("&briefing=true"), "{first}");
        assert!(first.contains("&briefing_budget=6000"), "{first}");
        // ...and the session is marked as briefed.
        assert!(data_dir.join("briefed").join("session_abc").is_file());

        // Second prompt: the handoff is still fetched and printed (cheap and
        // self-limiting), but the briefing params are gone so the server
        // does not recompose the brief on every prompt.
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            kimi_hook_args("user-prompt-submit", &base),
            payload,
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"AMWS-HANDOFF-DELTA\n");
        let second = first_request(&mut requests).await.unwrap();
        assert!(second.starts_with("GET /handoff?"), "{second}");
        assert!(second.contains("agent=kimi-code"), "{second}");
        assert!(second.contains("session_id=session_abc"), "{second}");
        assert!(second.contains("&cwd="), "{second}");
        assert!(!second.contains("briefing"), "{second}");
    }

    #[tokio::test]
    async fn kimi_user_prompt_briefing_fallback_key_hashes_agent_and_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let cwd = tmp.path().join("repo");
        std::fs::create_dir(&cwd).unwrap();
        write_briefing_marker(&cwd);
        let (base, mut requests) = serve_requests("200 OK", "AMWS-HANDOFF-DELTA").await;
        // No session id in the payload: the briefed marker is keyed by a
        // stable hash of agent+cwd, so a session-less payload still briefs
        // only once.
        let payload = serde_json::json!({"cwd": cwd, "prompt": "hi"}).to_string();

        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            kimi_hook_args("user-prompt", &base),
            payload.clone(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"AMWS-HANDOFF-DELTA\n");
        let first = first_request(&mut requests).await.unwrap();
        assert!(first.contains("&briefing=true"), "{first}");
        let expected_key = lower_hex(Sha256::digest(
            format!("kimi-code\n{}", cwd.to_str().unwrap()).as_bytes(),
        ));
        assert!(data_dir.join("briefed").join(expected_key).is_file());

        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            kimi_hook_args("user-prompt", &base),
            payload,
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"AMWS-HANDOFF-DELTA\n");
        let second = first_request(&mut requests).await.unwrap();
        assert!(second.starts_with("GET /handoff?"), "{second}");
        assert!(!second.contains("briefing"), "{second}");
    }

    #[tokio::test]
    async fn kimi_user_prompt_without_briefing_creates_no_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let cwd = tmp.path().join("repo");
        std::fs::create_dir(&cwd).unwrap();
        // The repo's own marker, with no `[briefing]`. Without one, the
        // developer's `~/.ai-memory.toml` applies to every cwd and can opt
        // this repo into the brief.
        std::fs::write(cwd.join(".ai-memory.toml"), "project = \"repo\"\n").unwrap();
        let (base, mut requests) = serve_requests("404 Not Found", "").await;

        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            kimi_hook_args("user-prompt-submit", &base),
            serde_json::json!({
                "session_id": "session_abc",
                "cwd": cwd,
                "prompt": "hi"
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        let request = first_request(&mut requests).await.unwrap();
        assert!(request.starts_with("GET /handoff?"), "{request}");
        assert!(!request.contains("briefing"), "{request}");
        // Only the profile digest's own gate is written; no brief marker.
        let markers: Vec<String> = std::fs::read_dir(data_dir.join("briefed"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(markers, vec!["profile-session_abc".to_owned()]);
    }

    /// Kimi re-fetches on every prompt, so the profile digest rides the first
    /// prompt only: later prompts of the session send `profile_digest=0`.
    #[tokio::test]
    async fn kimi_delivers_the_profile_digest_on_the_first_prompt_only() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let cwd = tmp.path().join("repo");
        std::fs::create_dir(&cwd).unwrap();
        let (base, mut requests) = serve_requests("404 Not Found", "").await;
        let prompt = || {
            serde_json::json!({ "session_id": "session_k", "cwd": cwd, "prompt": "hi" }).to_string()
        };
        for _ in 0..2 {
            let mut stdout = Vec::new();
            run_with_payload(
                Some(data_dir.clone()),
                kimi_hook_args("user-prompt-submit", &base),
                prompt(),
                &mut stdout,
                |_, _| Ok(()),
            )
            .await
            .unwrap();
        }
        let first = first_request(&mut requests).await.unwrap();
        let second = first_request(&mut requests).await.unwrap();
        assert!(!first.contains("profile_digest"), "{first}");
        assert!(second.contains("&profile_digest=0"), "{second}");
    }

    #[tokio::test]
    async fn grok_session_start_never_fetches_the_handoff() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "AMWS-HANDOFF-DELTA").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().to_path_buf()),
            grok_hook_args("session-start", &base),
            serde_json::json!({"session_id": "grok-session", "cwd": tmp.path()}).to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        while let Some(request) = first_request(&mut requests).await {
            assert!(!request.starts_with("GET /handoff"), "{request}");
        }
    }

    #[tokio::test]
    async fn grok_user_prompt_does_not_fetch_the_handoff() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "AMWS-HANDOFF-DELTA").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().to_path_buf()),
            grok_hook_args("user-prompt", &base),
            serde_json::json!({
                "session_id": "grok-session",
                "cwd": tmp.path(),
                "prompt": "hello"
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        // Grok discards allowing UserPromptSubmit stdout. Fetching would
        // accept the handoff and then throw the body away.
        assert_eq!(stdout, b"{}\n");
        while let Some(request) = first_request(&mut requests).await {
            assert!(
                !request.starts_with("GET /handoff"),
                "grok user-prompt must not accept the handoff: {request}"
            );
        }
    }

    #[tokio::test]
    async fn grok_user_prompt_submit_stem_does_not_fetch_the_handoff() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let cwd = tmp.path().join("repo");
        std::fs::create_dir(&cwd).unwrap();
        write_briefing_marker(&cwd);
        let (base, mut requests) = serve_requests("200 OK", "AMWS-HANDOFF-DELTA").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir),
            grok_hook_args("user-prompt-submit", &base),
            serde_json::json!({
                "session_id": "grok-session",
                "cwd": cwd,
                "prompt": "hi"
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();

        assert_eq!(stdout, b"{}\n");
        while let Some(request) = first_request(&mut requests).await {
            assert!(
                !request.starts_with("GET /handoff"),
                "briefing opt-in must not make grok fetch /handoff: {request}"
            );
        }
    }

    #[tokio::test]
    async fn grok_post_tool_prints_additional_context_once() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let (base, mut requests) = serve_requests("200 OK", "AMWS-HANDOFF-DELTA").await;
        let payload = serde_json::json!({
            "session_id": "grok-session",
            "cwd": tmp.path(),
            "tool_name": "read_file"
        })
        .to_string();

        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            grok_hook_args("post-tool-use", &base),
            payload.clone(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
        assert_eq!(
            envelope["hookSpecificOutput"]["hookEventName"],
            "PostToolUse"
        );
        assert_eq!(
            envelope["hookSpecificOutput"]["additionalContext"],
            "AMWS-HANDOFF-DELTA"
        );
        let first = first_request(&mut requests).await.unwrap();
        assert!(first.starts_with("GET /handoff?"), "{first}");
        assert!(first.contains("agent=grok"), "{first}");
        assert!(first.contains("session_id=grok-session"), "{first}");
        assert!(
            data_dir
                .join("handoff-shown")
                .join("grok-session")
                .is_file(),
            "shown marker missing"
        );

        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir),
            grok_hook_args("post-tool-use", &base),
            payload,
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"{}\n");
        assert!(
            first_request(&mut requests).await.is_none(),
            "second post-tool must not fetch again"
        );
    }

    #[tokio::test]
    async fn grok_post_tool_includes_briefing_when_the_marker_opts_in() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let cwd = tmp.path().join("repo");
        std::fs::create_dir(&cwd).unwrap();
        write_briefing_marker(&cwd);
        let (base, mut requests) = serve_requests("200 OK", "AMWS-HANDOFF-DELTA").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir),
            grok_hook_args("post-tool-use", &base),
            serde_json::json!({
                "session_id": "grok-session",
                "cwd": cwd,
                "tool_name": "read_file"
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        let request = first_request(&mut requests).await.unwrap();
        assert!(request.contains("&briefing=true"), "{request}");
        assert!(request.contains("&briefing_budget=6000"), "{request}");
        let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
        assert_eq!(
            envelope["hookSpecificOutput"]["additionalContext"],
            "AMWS-HANDOFF-DELTA"
        );
    }

    #[tokio::test]
    async fn grok_post_tool_skips_a_subagent_payload() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "AMWS-HANDOFF-DELTA").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().join("data")),
            grok_hook_args("post-tool-use", &base),
            serde_json::json!({
                "session_id": "child-session",
                "cwd": tmp.path(),
                "subagentType": "goal-plan-writer",
                "tool_name": "read_file"
            })
            .to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"{}\n");
        while let Some(request) = first_request(&mut requests).await {
            assert!(
                !request.starts_with("GET /handoff"),
                "a child session must not accept the parent handoff: {request}"
            );
        }
    }

    #[tokio::test]
    async fn grok_post_tool_without_handoff_prints_empty_object() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("404 Not Found", "").await;
        let mut stdout = Vec::new();
        run_with_payload(
            Some(tmp.path().join("data")),
            grok_hook_args("post-tool-use", &base),
            serde_json::json!({"session_id": "grok-session", "cwd": tmp.path()}).to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"{}\n");
        let request = first_request(&mut requests).await.unwrap();
        assert!(request.starts_with("GET /handoff?"), "{request}");
    }

    #[test]
    fn grok_additional_context_is_clipped_to_the_model_cap() {
        let long = "x".repeat(GROK_ADDITIONAL_CONTEXT_CHARS + 50);
        let envelope = grok_post_tool_handoff_envelope(&long);
        let note = envelope["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(note.ends_with("\n[truncated]"));
        assert!(note.chars().count() <= GROK_ADDITIONAL_CONTEXT_CHARS);
    }

    #[test]
    fn briefed_markers_are_bounded_and_keep_current() {
        let tmp = tempfile::tempdir().unwrap();
        let marker_dir = tmp.path().join("briefed");
        let count = MAX_BRIEFED_MARKERS + 20;
        for index in 0..count {
            mark_briefed(&marker_dir.join(format!("session-{index:04}")));
        }

        let retained = std::fs::read_dir(&marker_dir).unwrap().count();
        assert_eq!(retained, MAX_BRIEFED_MARKERS);
        assert!(
            marker_dir
                .join(format!("session-{:04}", count - 1))
                .is_file()
        );
    }
    #[test]
    fn inbox_notice_state_is_per_session_and_deduplicates_text() {
        let tmp = tempfile::tempdir().unwrap();
        let first =
            inbox_notice_state_path(tmp.path(), "claude-code", Some("session-a"), Some("/repo"));
        let same =
            inbox_notice_state_path(tmp.path(), "claude-code", Some("session-a"), Some("/repo"));
        let second =
            inbox_notice_state_path(tmp.path(), "claude-code", Some("session-b"), Some("/repo"));
        assert_eq!(first, same);
        assert_ne!(first, second);

        assert!(!inbox_notice_already_shown(&first, "1 message"));
        mark_inbox_notice_shown(&first, "1 message");
        assert!(inbox_notice_already_shown(&first, "1 message"));
        assert!(!inbox_notice_already_shown(&first, "2 messages"));
        mark_inbox_notice_shown(&first, "2 messages");
        assert!(inbox_notice_already_shown(&first, "2 messages"));
    }

    fn codex_args(event: &str, server_url: &str) -> HookArgs {
        let mut args = claude_args(event, server_url);
        args.agent = "codex".into();
        args
    }

    async fn run_hook(data_dir: &Path, args: HookArgs, payload: serde_json::Value) -> Vec<u8> {
        let mut stdout = Vec::new();
        run_with_payload(
            Some(data_dir.to_path_buf()),
            args,
            payload.to_string(),
            &mut stdout,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        stdout
    }

    /// Every request the stub saw, waiting briefly for each.
    async fn all_requests(
        requests: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    ) -> Vec<String> {
        let mut seen = Vec::new();
        while let Some(request) = first_request(requests).await {
            seen.push(request);
        }
        seen
    }

    fn recap_requests(seen: &[String]) -> Vec<&String> {
        seen.iter()
            .filter(|r| r.starts_with("GET /recap"))
            .collect()
    }

    #[tokio::test]
    async fn claude_reload_prompt_prints_the_recap_envelope() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "RECAP-BODY").await;
        let stdout = run_hook(
            &tmp.path().join("data"),
            claude_args("user-prompt-submit", &base),
            serde_json::json!({
                "session_id": "claude-session",
                "cwd": tmp.path(),
                "prompt": "reload context after last compaction, then go"
            }),
        )
        .await;
        let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
        assert_eq!(
            envelope["hookSpecificOutput"]["hookEventName"],
            "UserPromptSubmit"
        );
        assert_eq!(
            envelope["hookSpecificOutput"]["additionalContext"],
            "RECAP-BODY"
        );
        let seen = all_requests(&mut requests).await;
        let recap = recap_requests(&seen);
        assert_eq!(recap.len(), 1, "{seen:?}");
        assert!(
            recap[0].contains("session_id=claude-session"),
            "{}",
            recap[0]
        );
        assert!(recap[0].contains("agent=claude-code"), "{}", recap[0]);
        assert!(!recap[0].contains("budget="), "{}", recap[0]);
    }

    #[tokio::test]
    async fn codex_reload_prompt_asks_for_a_smaller_recap() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "RECAP-BODY").await;
        let stdout = run_hook(
            &tmp.path().join("data"),
            codex_args("user-prompt-submit", &base),
            serde_json::json!({
                "session_id": "codex-session",
                "cwd": tmp.path(),
                "prompt": "Reload context"
            }),
        )
        .await;
        let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
        assert_eq!(
            envelope["hookSpecificOutput"]["additionalContext"],
            "RECAP-BODY"
        );
        let seen = all_requests(&mut requests).await;
        let recap = recap_requests(&seen);
        assert_eq!(recap.len(), 1, "{seen:?}");
        assert!(recap[0].contains("budget=6000"), "{}", recap[0]);
    }

    #[tokio::test]
    async fn ordinary_prompt_does_not_fetch_a_recap() {
        // The hook resolves markers against the live home, where a
        // contributor's own `~/.ai-memory.toml` applies to every cwd.
        if !ai_memory_test_support::running_with_empty_home() {
            return ai_memory_test_support::rerun_with_empty_home(concat!(
                module_path!(),
                "::ordinary_prompt_does_not_fetch_a_recap"
            ));
        }
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "RECAP-BODY").await;
        let stdout = run_hook(
            &tmp.path().join("data"),
            claude_args("user-prompt-submit", &base),
            serde_json::json!({
                "session_id": "claude-session",
                "cwd": tmp.path(),
                "prompt": "can you reload context later?"
            }),
        )
        .await;
        assert_eq!(stdout, b"{}\n");
        let seen = all_requests(&mut requests).await;
        assert!(recap_requests(&seen).is_empty(), "{seen:?}");
    }

    #[tokio::test]
    async fn qwen_ignores_unsubmitted_prompt_for_reload_detection() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "RECAP-BODY").await;
        let mut args = claude_args("user-prompt-submit", &base);
        args.agent = "qwen-code".into();
        let stdout = run_hook(
            &tmp.path().join("data"),
            args,
            serde_json::json!({
                "session_id": "qwen-session",
                "cwd": tmp.path(),
                "prompt": "reload context",
                "submitted_prompt": "keep working"
            }),
        )
        .await;
        assert!(stdout.is_empty());
        let seen = all_requests(&mut requests).await;
        assert!(recap_requests(&seen).is_empty(), "{seen:?}");
    }

    #[tokio::test]
    async fn qwen_submitted_reload_prompt_fetches_a_recap() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "RECAP-BODY").await;
        let mut args = claude_args("user-prompt-submit", &base);
        args.agent = "qwen-code".into();
        let stdout = run_hook(
            &tmp.path().join("data"),
            args,
            serde_json::json!({
                "session_id": "qwen-session",
                "cwd": tmp.path(),
                "prompt": "automated continuation",
                "submitted_prompt": "reload context"
            }),
        )
        .await;
        let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
        assert_eq!(
            envelope["hookSpecificOutput"]["additionalContext"],
            "RECAP-BODY"
        );
        let seen = all_requests(&mut requests).await;
        assert_eq!(recap_requests(&seen).len(), 1, "{seen:?}");
    }

    #[tokio::test]
    async fn cursor_running_claude_settings_does_not_fetch_a_recap() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", "RECAP-BODY").await;
        let stdout = run_hook(
            &tmp.path().join("data"),
            claude_args("user-prompt-submit", &base),
            serde_json::json!({
                "session_id": "cursor-session",
                "cwd": tmp.path(),
                "cursor_version": "2.0.0",
                "prompt": "reload context"
            }),
        )
        .await;
        assert!(!String::from_utf8_lossy(&stdout).contains("RECAP-BODY"));
        let seen = all_requests(&mut requests).await;
        assert!(recap_requests(&seen).is_empty(), "{seen:?}");
    }

    /// The client only re-asks for a mid-session project brief when the marker
    /// routing changed, and never records an oversized routing (#2103).
    #[test]
    fn project_brief_state_tracks_the_last_marker_routing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = project_brief_state_path(tmp.path(), "claude-code", Some("s1"), Some("/w/api"));
        let api = "&project=api&project_src=marker";
        // Nothing recorded yet, so the first marker-routed prompt asks.
        assert!(!project_brief_state_matches(&path, api));
        record_project_brief_state(&path, api);
        // The same routing on the next prompt matches: the client stays quiet.
        assert!(project_brief_state_matches(&path, api));
        // A move into another project changes the routing, so the client re-asks.
        assert!(!project_brief_state_matches(
            &path,
            "&project=web&project_src=marker"
        ));
        // An oversized routing is refused, so the file keeps the old value and a
        // hostile server cannot park unbounded text here.
        let huge = "x".repeat(PROJECT_BRIEF_STATE_MAX_BYTES + 1);
        record_project_brief_state(&path, &huge);
        assert!(!project_brief_state_matches(&path, &huge));
        assert!(project_brief_state_matches(&path, api));
    }

    /// A Claude Code prompt whose marker routes to a declared project asks for
    /// that project's brief; a Cursor payload running the same Claude hook
    /// settings asks nothing (#2103).
    #[tokio::test]
    async fn project_change_brief_skips_a_cursor_payload() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("repo");
        std::fs::create_dir(&cwd).unwrap();
        std::fs::write(cwd.join(".ai-memory.toml"), "project = \"other\"\n").unwrap();

        // Claude Code: the marker routing triggers one project-change brief.
        let (base, mut requests) = serve_requests("200 OK", "BRIEF-BODY").await;
        let stdout = run_hook(
            &tmp.path().join("data-claude"),
            claude_args("user-prompt-submit", &base),
            serde_json::json!({
                "session_id": "claude-session",
                "cwd": cwd,
                "prompt": "hello"
            }),
        )
        .await;
        assert!(String::from_utf8_lossy(&stdout).contains("BRIEF-BODY"));
        let seen = all_requests(&mut requests).await;
        assert!(
            seen.iter().any(|r| r.contains("project_change=1")),
            "claude prompt must ask for the project brief: {seen:?}"
        );

        // Cursor runs the same Claude hook settings: it must not ask.
        let (base2, mut requests2) = serve_requests("200 OK", "BRIEF-BODY").await;
        let _ = run_hook(
            &tmp.path().join("data-cursor"),
            claude_args("user-prompt-submit", &base2),
            serde_json::json!({
                "session_id": "cursor-session",
                "cwd": cwd,
                "cursor_version": "2.0.0",
                "prompt": "hello"
            }),
        )
        .await;
        let seen2 = all_requests(&mut requests2).await;
        assert!(
            !seen2.iter().any(|r| r.contains("project_change=1")),
            "a Cursor payload must not ask for the project brief: {seen2:?}"
        );
    }

    #[tokio::test]
    async fn recap_server_down_leaves_the_prompt_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let stdout = run_hook(
            &tmp.path().join("data"),
            claude_args("user-prompt-submit", &dead_server_url()),
            serde_json::json!({
                "session_id": "claude-session",
                "cwd": tmp.path(),
                "prompt": "reload context"
            }),
        )
        .await;
        assert_eq!(stdout, b"{}\n");
    }

    #[tokio::test]
    async fn grok_reload_prompt_marks_and_never_fetches() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let (base, mut requests) = serve_requests("200 OK", "RECAP-BODY").await;
        let stdout = run_hook(
            &data_dir,
            grok_hook_args("user-prompt", &base),
            serde_json::json!({
                "session_id": "grok-session",
                "cwd": tmp.path(),
                "prompt": "reload context, then continue"
            }),
        )
        .await;
        assert_eq!(stdout, b"{}\n");
        let seen = all_requests(&mut requests).await;
        assert!(recap_requests(&seen).is_empty(), "{seen:?}");
        assert!(
            data_dir
                .join("recap-pending")
                .join("grok-session")
                .is_file(),
            "recap marker missing"
        );
    }

    fn grok_tool_payload(cwd: &Path) -> serde_json::Value {
        serde_json::json!({
            "session_id": "grok-session",
            "cwd": cwd,
            "tool_name": "read_file"
        })
    }

    /// The handoff was already shown, so only the recap can be fetched.
    fn mark_handoff_shown(data_dir: &Path) {
        let shown = data_dir.join("handoff-shown");
        std::fs::create_dir_all(&shown).unwrap();
        std::fs::write(shown.join("grok-session"), b"").unwrap();
    }

    fn write_recap_marker(data_dir: &Path, age: Duration) {
        let dir = data_dir.join("recap-pending");
        std::fs::create_dir_all(&dir).unwrap();
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .saturating_sub(age)
            .as_secs();
        std::fs::write(dir.join("grok-session"), at.to_string()).unwrap();
    }

    #[tokio::test]
    async fn grok_post_tool_delivers_the_recap_once() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        mark_handoff_shown(&data_dir);
        write_recap_marker(&data_dir, Duration::from_secs(5));
        let (base, mut requests) = serve_requests("200 OK", "RECAP-BODY").await;

        let stdout = run_hook(
            &data_dir,
            grok_hook_args("post-tool-use", &base),
            grok_tool_payload(tmp.path()),
        )
        .await;
        let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
        assert_eq!(
            envelope["hookSpecificOutput"]["hookEventName"],
            "PostToolUse"
        );
        assert_eq!(
            envelope["hookSpecificOutput"]["additionalContext"],
            "RECAP-BODY"
        );
        assert!(!data_dir.join("recap-pending").join("grok-session").exists());
        let seen = all_requests(&mut requests).await;
        let recap = recap_requests(&seen);
        assert_eq!(recap.len(), 1, "{seen:?}");
        assert!(recap[0].contains("agent=grok"), "{}", recap[0]);

        let stdout = run_hook(
            &data_dir,
            grok_hook_args("post-tool-use", &base),
            grok_tool_payload(tmp.path()),
        )
        .await;
        assert!(!String::from_utf8_lossy(&stdout).contains("RECAP-BODY"));
        let seen = all_requests(&mut requests).await;
        assert!(recap_requests(&seen).is_empty(), "{seen:?}");
    }

    #[tokio::test]
    async fn grok_recap_sharing_a_handoff_asks_for_the_room_left() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        write_recap_marker(&data_dir, Duration::from_secs(5));
        // The fake server answers both GETs with this 3,000-char body.
        let body: &'static str = Box::leak("H".repeat(3_000).into_boxed_str());
        let (base, mut requests) = serve_requests("200 OK", body).await;
        let stdout = run_hook(
            &data_dir,
            grok_hook_args("post-tool-use", &base),
            grok_tool_payload(tmp.path()),
        )
        .await;
        let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
        let context = envelope["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert_eq!(context.chars().count(), 3_000 + 2 + 3_000);
        let seen = all_requests(&mut requests).await;
        let recap = recap_requests(&seen);
        assert_eq!(recap.len(), 1, "{seen:?}");
        // 10,000 minus the handoff and the blank line joining them.
        assert!(recap[0].contains("budget=6998"), "{}", recap[0]);
    }

    #[tokio::test]
    async fn grok_recap_waits_for_the_next_tool_when_a_handoff_leaves_no_room() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        write_recap_marker(&data_dir, Duration::from_secs(5));
        let body: &'static str = Box::leak("H".repeat(9_000).into_boxed_str());
        let (base, mut requests) = serve_requests("200 OK", body).await;
        let stdout = run_hook(
            &data_dir,
            grok_hook_args("post-tool-use", &base),
            grok_tool_payload(tmp.path()),
        )
        .await;
        let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
        assert_eq!(
            envelope["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            9_000,
            "only the handoff"
        );
        let seen = all_requests(&mut requests).await;
        assert!(recap_requests(&seen).is_empty(), "{seen:?}");
        assert!(
            data_dir
                .join("recap-pending")
                .join("grok-session")
                .is_file(),
            "the recap must stay pending"
        );

        // The next tool result has the whole context to itself.
        let stdout = run_hook(
            &data_dir,
            grok_hook_args("post-tool-use", &base),
            grok_tool_payload(tmp.path()),
        )
        .await;
        assert!(!stdout.is_empty());
        let seen = all_requests(&mut requests).await;
        let recap = recap_requests(&seen);
        assert_eq!(recap.len(), 1, "{seen:?}");
        assert!(!recap[0].contains("budget="), "{}", recap[0]);
        assert!(!data_dir.join("recap-pending").join("grok-session").exists());
    }

    #[tokio::test]
    async fn grok_stale_recap_marker_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        mark_handoff_shown(&data_dir);
        write_recap_marker(&data_dir, Duration::from_secs(31 * 60));
        let (base, mut requests) = serve_requests("200 OK", "RECAP-BODY").await;
        let stdout = run_hook(
            &data_dir,
            grok_hook_args("post-tool-use", &base),
            grok_tool_payload(tmp.path()),
        )
        .await;
        assert!(!String::from_utf8_lossy(&stdout).contains("RECAP-BODY"));
        let seen = all_requests(&mut requests).await;
        assert!(recap_requests(&seen).is_empty(), "{seen:?}");
        assert!(!data_dir.join("recap-pending").join("grok-session").exists());
    }

    #[tokio::test]
    async fn grok_session_end_removes_the_recap_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        write_recap_marker(&data_dir, Duration::from_secs(5));
        run_hook(
            &data_dir,
            grok_hook_args("session-end", &dead_server_url()),
            serde_json::json!({ "session_id": "grok-session", "cwd": tmp.path() }),
        )
        .await;
        assert!(!data_dir.join("recap-pending").join("grok-session").exists());
    }

    fn droid_args(event: &str, server_url: &str) -> HookArgs {
        let mut args = claude_args(event, server_url);
        args.agent = "droid".into();
        args
    }

    fn session_start_payload(cwd: &Path, session_id: &str, source: &str) -> serde_json::Value {
        serde_json::json!({
            "hook_event_name": "SessionStart",
            "session_id": session_id,
            "cwd": cwd,
            "source": source,
        })
    }

    #[tokio::test]
    async fn compact_session_start_injects_the_anchor_and_never_claims_a_handoff() {
        type Args = fn(&str, &str) -> HookArgs;
        let agents: [(&str, Args); 3] = [
            ("claude-code", claude_args),
            ("codex", codex_args),
            ("droid", droid_args),
        ];
        for (agent, args) in agents {
            let tmp = tempfile::tempdir().unwrap();
            let (base, mut requests) = serve_requests("200 OK", ANCHOR_SAMPLE).await;
            let stdout = run_hook(
                &tmp.path().join("data"),
                args("session-start", &base),
                session_start_payload(tmp.path(), "compacted-session", "compact"),
            )
            .await;
            let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
            assert_eq!(
                envelope,
                serde_json::json!({
                    "hookSpecificOutput": {
                        "hookEventName": "SessionStart",
                        "additionalContext": ANCHOR_SAMPLE,
                    }
                }),
                "{agent}"
            );
            let seen = all_requests(&mut requests).await;
            assert!(
                !seen.iter().any(|r| r.starts_with("GET /handoff")),
                "{agent}: a compaction must not claim a handoff: {seen:?}"
            );
            let recap = recap_requests(&seen);
            assert_eq!(recap.len(), 1, "{agent}: {seen:?}");
            for part in [
                "mode=anchor",
                "budget=2000",
                "session_id=compacted-session",
                &format!("agent={agent}"),
            ] {
                assert!(recap[0].contains(part), "{agent}: {part}: {}", recap[0]);
            }
            // The session-start drain still runs first, so the compaction's
            // own boundary reaches the server before the anchor reads it.
            let drain = seen.iter().position(|r| r.starts_with("POST /hook"));
            let anchor = seen.iter().position(|r| r.starts_with("GET /recap"));
            assert!(drain.is_some() && drain < anchor, "{agent}: {seen:?}");
        }
    }

    const ANCHOR_SAMPLE: &str = "> 🧭 ai-memory: post-compaction anchor for this session (compacted-session)\n> The summary may have lost detail.";

    /// An older server ignores `mode=anchor` and answers with the full recap
    /// or its "no compaction" notice; an unknown or refused session gets the
    /// anchor's own notice. None of them is injected.
    #[tokio::test]
    async fn compact_session_start_injects_only_a_real_anchor() {
        for body in [
            "> 🧭 ai-memory: compaction recap for this session\n<!-- ai-memory:untrusted-history:start -->\nold recap",
            "> 🧭 ai-memory: no compaction is recorded for this session yet.",
            ai_memory_core::compaction_recap::NO_ANCHOR_SESSION_NOTICE,
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let (base, mut requests) = serve_requests("200 OK", body).await;
            let stdout = run_hook(
                &tmp.path().join("data"),
                claude_args("session-start", &base),
                session_start_payload(tmp.path(), "compacted-session", "compact"),
            )
            .await;
            assert_eq!(stdout, b"{}\n", "{body}");
            let seen = all_requests(&mut requests).await;
            assert_eq!(recap_requests(&seen).len(), 1, "{seen:?}");
            assert!(
                !seen.iter().any(|r| r.starts_with("GET /handoff")),
                "{seen:?}"
            );
        }
    }

    #[tokio::test]
    async fn compact_session_start_with_the_server_down_prints_the_empty_reply() {
        let tmp = tempfile::tempdir().unwrap();
        let stdout = run_hook(
            &tmp.path().join("data"),
            claude_args("session-start", &dead_server_url()),
            session_start_payload(tmp.path(), "compacted-session", "compact"),
        )
        .await;
        assert_eq!(stdout, b"{}\n");
    }

    #[tokio::test]
    async fn compact_session_start_with_no_anchor_never_falls_back_to_a_handoff() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("404 Not Found", "").await;
        let stdout = run_hook(
            &tmp.path().join("data"),
            codex_args("session-start", &base),
            session_start_payload(tmp.path(), "compacted-session", "compact"),
        )
        .await;
        assert_eq!(stdout, b"{}\n");
        let seen = all_requests(&mut requests).await;
        assert_eq!(recap_requests(&seen).len(), 1, "{seen:?}");
        assert!(
            !seen.iter().any(|r| r.starts_with("GET /handoff")),
            "{seen:?}"
        );
    }

    #[tokio::test]
    async fn other_session_start_sources_still_fetch_the_handoff() {
        for source in ["startup", "resume", "clear"] {
            let tmp = tempfile::tempdir().unwrap();
            let (base, mut requests) = serve_requests("200 OK", "HANDOFF-BODY").await;
            let stdout = run_hook(
                &tmp.path().join("data"),
                claude_args("session-start", &base),
                session_start_payload(tmp.path(), "fresh-session", source),
            )
            .await;
            let envelope: serde_json::Value = serde_json::from_slice(stdout.trim_ascii()).unwrap();
            assert_eq!(
                envelope["hookSpecificOutput"]["additionalContext"], "HANDOFF-BODY",
                "{source}"
            );
            let seen = all_requests(&mut requests).await;
            assert!(
                seen.iter().any(|r| r.starts_with("GET /handoff?")),
                "{source}: {seen:?}"
            );
            assert!(recap_requests(&seen).is_empty(), "{source}: {seen:?}");
        }
    }

    #[test]
    fn only_the_documented_agents_inject_a_compaction_anchor() {
        let compact = serde_json::json!({ "source": "compact" });
        for agent in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::Droid] {
            assert!(injects_compaction_anchor(agent, &compact), "{agent:?}");
            assert!(!injects_compaction_anchor(
                agent,
                &serde_json::json!({ "source": "resume" })
            ));
        }
        // Muse reports a `compact` source but publishes no output contract
        // for it; Cursor running Claude Code's settings is unverified. Both
        // still count as a compaction, so neither claims the startup packet.
        let cursor = serde_json::json!({ "source": "compact", "cursor_version": "2.0.0" });
        assert!(!injects_compaction_anchor(AgentKind::Muse, &compact));
        assert!(!injects_compaction_anchor(AgentKind::ClaudeCode, &cursor));
        assert!(is_compaction_session_start(&compact));
        assert!(is_compaction_session_start(&cursor));
        assert!(!is_compaction_session_start(
            &serde_json::json!({ "source": "startup" })
        ));
    }

    /// Claude Code 2.1.323 sends `agent_id` on a subagent's compaction, and
    /// the session anchor is the parent's, so no agent injects it there. A
    /// main session started with `--agent` carries `agent_type` alone and
    /// keeps its anchor; a blank `agent_id` marks nothing.
    #[test]
    fn a_subagent_compaction_gets_no_anchor() {
        let subagent = serde_json::json!({
            "source": "compact",
            "agent_id": "a7",
            "agent_type": "Explore",
        });
        let main_with_agent = serde_json::json!({ "source": "compact", "agent_type": "reviewer" });
        let blank_id = serde_json::json!({ "source": "compact", "agent_id": " " });
        for agent in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::Droid] {
            assert!(!injects_compaction_anchor(agent, &subagent), "{agent:?}");
            assert!(
                injects_compaction_anchor(agent, &main_with_agent),
                "{agent:?}"
            );
            assert!(injects_compaction_anchor(agent, &blank_id), "{agent:?}");
        }
        assert!(is_compaction_session_start(&subagent));
    }

    /// A compaction `SessionStart` from an agent without a verified anchor
    /// contract (Muse, or Cursor running Claude Code's settings) is still
    /// mid-session: it must not claim a pending handoff, recovery snapshot or
    /// brief, and gets no anchor either.
    #[tokio::test]
    async fn unverified_compact_session_start_claims_nothing_and_gets_no_anchor() {
        for (name, agent, cursor) in [("muse", "muse", false), ("cursor", "claude-code", true)] {
            let tmp = tempfile::tempdir().unwrap();
            let (base, mut requests) = serve_requests("200 OK", ANCHOR_SAMPLE).await;
            let mut args = claude_args("session-start", &base);
            args.agent = agent.into();
            let mut payload = session_start_payload(tmp.path(), "compacted-session", "compact");
            if cursor {
                payload["cursor_version"] = "2.0.0".into();
            }
            let stdout = run_hook(&tmp.path().join("data"), args, payload).await;
            let stdout = String::from_utf8_lossy(&stdout);
            assert!(
                !stdout.contains("post-compaction anchor"),
                "{name}: {stdout}"
            );
            let seen = all_requests(&mut requests).await;
            assert!(
                !seen.iter().any(|r| r.starts_with("GET /handoff")),
                "{name}: a compaction must not claim a handoff: {seen:?}"
            );
            assert!(recap_requests(&seen).is_empty(), "{name}: {seen:?}");
        }
    }

    /// A subagent's compaction `SessionStart` (Claude Code 2.1.323 adds the
    /// subagent's `agent_id`) never fetches or prints the parent's anchor and
    /// claims nothing, while the compaction itself still reaches the server.
    #[tokio::test]
    async fn subagent_compact_session_start_fetches_no_anchor() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, mut requests) = serve_requests("200 OK", ANCHOR_SAMPLE).await;
        let mut payload = session_start_payload(tmp.path(), "compacted-session", "compact");
        payload["agent_id"] = "a7".into();
        payload["agent_type"] = "Explore".into();
        let stdout = run_hook(
            &tmp.path().join("data"),
            claude_args("session-start", &base),
            payload,
        )
        .await;
        let stdout = String::from_utf8_lossy(&stdout);
        assert!(!stdout.contains("post-compaction anchor"), "{stdout}");
        let seen = all_requests(&mut requests).await;
        assert!(recap_requests(&seen).is_empty(), "{seen:?}");
        assert!(
            !seen.iter().any(|r| r.starts_with("GET /handoff")),
            "a compaction must not claim a handoff: {seen:?}"
        );
        assert!(
            seen.iter().any(|r| r.starts_with("POST /hook")),
            "the compaction itself is still captured: {seen:?}"
        );
    }

    #[test]
    fn antigravity_statusline_records_usage_and_chains_existing_command() {
        use base64::Engine as _;
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let payload = serde_json::json!({
            "cwd": "/tmp/proj",
            "session_id": "agy-status-1",
            "model": { "id": "Gemini 3.8 Flash", "display_name": "Gemini 3.8 Flash" },
            "context_window": {
                "total_input_tokens": 1234,
                "total_output_tokens": 567,
                "used_percentage": 15.0
            }
        });
        let raw_bytes = serde_json::to_vec(&payload).unwrap();

        // 1. Unchained: records snapshot, prints nothing to stdout, exits 0.
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_antigravity_statusline(&data_dir, None, &raw_bytes, &mut out, &mut err);
        assert_eq!(code, 0);
        assert!(
            out.is_empty(),
            "unchained statusline must emit empty stdout"
        );
        let usage =
            crate::commands::session_usage::read_antigravity_usage(&data_dir, "agy-status-1")
                .expect("statusline must persist nonzero usage");
        assert_eq!(usage.input_tokens, 1234);
        assert_eq!(usage.output_tokens, 567);
        assert_eq!(usage.model.as_deref(), Some("Gemini 3.8 Flash"));

        // 2. Chained user command: receives exact stdin bytes, stdout and exit
        //    code are forwarded untouched, and higher counters update snapshot.
        let next_payload = serde_json::json!({
            "session_id": "agy-status-1",
            "context_window": {
                "total_input_tokens": 2000,
                "total_output_tokens": 900
            }
        });
        let next_bytes = serde_json::to_vec(&next_payload).unwrap();
        #[cfg(not(windows))]
        let user_cmd = "cat; printf 'status-preview'; exit 7";
        #[cfg(windows)]
        let user_cmd = "more & echo status-preview & exit /b 7";
        let b64 = base64::engine::general_purpose::STANDARD.encode(user_cmd);
        let mut out2 = Vec::new();
        let mut err2 = Vec::new();
        let code2 =
            run_antigravity_statusline(&data_dir, Some(&b64), &next_bytes, &mut out2, &mut err2);
        assert_eq!(code2, 7, "chained command exit code must be forwarded");
        let out_str = String::from_utf8_lossy(&out2);
        assert!(
            out_str.contains("agy-status-1") && out_str.contains("status-preview"),
            "chained command must receive stdin and forward stdout: {out_str}"
        );
        let updated =
            crate::commands::session_usage::read_antigravity_usage(&data_dir, "agy-status-1")
                .expect("chained statusline must still update usage");
        assert_eq!(updated.input_tokens, 2000);
        assert_eq!(updated.output_tokens, 900);
    }

    #[tokio::test]
    async fn antigravity_acp_stop_reports_only_its_measured_transcript_steps() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let home = tmp.path().join("home");
        let proj = tmp.path().join("project");
        fs::create_dir_all(&proj).unwrap();
        let path = agy_transcript(&home, "agy-acp");
        append_user_input(&path, 50, "A short prompt");
        let response = |step, status, input, cached, output| {
            serde_json::json!({
                "step_index": step, "type": "PLANNER_RESPONSE", "status": status,
                "input_tokens": input, "cache_read_tokens": cached, "output_tokens": output,
                "model": "gemini-4-carbon-medium", "thinking": "PRIVATE STEP TEXT"
            })
        };
        let steps = [
            response(52, "DONE", 3000, 71000, 593),
            response(52, "DONE", 2979, 71901, 594),
            response(55, "IN_PROGRESS", 75725, 0, 1),
            response(55, "DONE", 75725, 0, 381),
            serde_json::json!({
                "step_index": 57, "source": "SYSTEM", "type": "CHECKPOINT", "status": "DONE",
                "input_tokens": 100, "cache_read_tokens": 0, "output_tokens": 25
            }),
        ];
        fs::write(
            path.with_file_name("transcript_full.jsonl"),
            steps.map(|s| s.to_string()).join("\n"),
        )
        .unwrap();
        for (session, expected) in [("agy-acp", true), ("agy-acp", true), ("other", false)] {
            let payload = agy_event_payload(
                session,
                &proj,
                &path,
                serde_json::json!({
                    "fullyIdle": true, "terminationReason": "NO_TOOL_CALL"
                }),
            );
            run_agy_hook(&data, &home, "stop", payload).await;
            let entries = take_spooled_entries(&data);
            let stop = entries
                .iter()
                .find(|e| query_param(&e.url, "event") == Some("stop"))
                .unwrap();
            assert!(!stop.body.contains("PRIVATE STEP TEXT"));
            let body: serde_json::Value = serde_json::from_str(&stop.body).unwrap();
            if expected {
                assert_eq!(
                    body["_ai_memory_usage"],
                    serde_json::json!({
                        "input_tokens": 78804, "cache_read_tokens": 71901,
                        "output_tokens": 1000, "cache_write_tokens": 0,
                        "model": "gemini-4-carbon-medium"
                    })
                );
            } else {
                assert!(body.get("_ai_memory_usage").is_none());
            }
        }
        let statusline = serde_json::json!({
            "session_id": "agy-acp",
            "context_window": { "total_input_tokens": 123, "total_output_tokens": 7 }
        });
        assert!(
            crate::commands::session_usage::record_antigravity_statusline_usage(&data, &statusline)
        );
        let payload = agy_event_payload(
            "agy-acp",
            &proj,
            &path,
            serde_json::json!({
                "fullyIdle": true, "terminationReason": "NO_TOOL_CALL"
            }),
        );
        run_agy_hook(&data, &home, "stop", payload).await;
        let entries = take_spooled_entries(&data);
        let stop = entries
            .iter()
            .find(|e| query_param(&e.url, "event") == Some("stop"))
            .unwrap();
        let body: serde_json::Value = serde_json::from_str(&stop.body).unwrap();
        assert_eq!(body["_ai_memory_usage"]["input_tokens"], 123);
        assert_eq!(body["_ai_memory_usage"]["output_tokens"], 7);
    }

    #[tokio::test]
    async fn antigravity_stop_and_session_end_attach_cached_usage_and_omit_when_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let proj = tmp.path().join("proj");
        fs::create_dir_all(&proj).unwrap();

        // Percentage-only statusline payload must leave usage unknown.
        let pct_only = serde_json::to_vec(&serde_json::json!({
            "session_id": "agy-conv-pct",
            "context_window": { "used_percentage": 50.0, "context_window_size": 1_000_000 }
        }))
        .unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            run_antigravity_statusline(&data_dir, None, &pct_only, &mut out, &mut err),
            0
        );

        // Stop for agy-conv-pct must omit `_ai_memory_usage`.
        let mut stop_out = Vec::new();
        run_with_payload(
            Some(data_dir.clone()),
            antigravity_hook_args("stop", "http://127.0.0.1:49374"),
            serde_json::json!({
                "conversationId": "agy-conv-pct",
                "cwd": proj,
                "fullyIdle": true,
                "terminationReason": "NO_TOOL_CALL"
            })
            .to_string(),
            &mut stop_out,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        let spool = hook_spool::spool_dir(&data_dir);
        let bodies: Vec<serde_json::Value> = fs::read_dir(&spool)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
            .map(|e| {
                let entry: serde_json::Value =
                    serde_json::from_slice(&fs::read(e.path()).unwrap()).unwrap();
                serde_json::from_str(entry["body"].as_str().unwrap()).unwrap()
            })
            .collect();
        assert_eq!(bodies.len(), 1);
        assert!(
            bodies[0].get("_ai_memory_usage").is_none(),
            "percentage-only statusline must omit _ai_memory_usage"
        );

        // Now record real nonzero usage for agy-conv-real and fire Stop + SessionEnd.
        let real_status = serde_json::to_vec(&serde_json::json!({
            "session_id": "agy-conv-real",
            "model": { "id": "Gemini 3.8 Pro" },
            "context_window": {
                "total_input_tokens": 4200,
                "total_output_tokens": 880
            }
        }))
        .unwrap();
        assert_eq!(
            run_antigravity_statusline(&data_dir, None, &real_status, &mut out, &mut err),
            0
        );
        for event in ["stop", "session-end"] {
            let mut hook_out = Vec::new();
            run_with_payload(
                Some(data_dir.clone()),
                antigravity_hook_args(event, "http://127.0.0.1:49374"),
                serde_json::json!({
                    "conversationId": "agy-conv-real",
                    "cwd": proj,
                    "fullyIdle": true,
                    "terminationReason": "NO_TOOL_CALL"
                })
                .to_string(),
                &mut hook_out,
                |_, _| Ok(()),
            )
            .await
            .unwrap();
        }
        let real_bodies: Vec<serde_json::Value> = fs::read_dir(&spool)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
            .map(|e| {
                let entry: serde_json::Value =
                    serde_json::from_slice(&fs::read(e.path()).unwrap()).unwrap();
                serde_json::from_str::<serde_json::Value>(entry["body"].as_str().unwrap()).unwrap()
            })
            .filter(|b| b["conversationId"].as_str() == Some("agy-conv-real"))
            .collect();
        assert_eq!(real_bodies.len(), 2);
        for body in real_bodies {
            let u = body
                .get("_ai_memory_usage")
                .expect("Antigravity Stop/SessionEnd must attach cached _ai_memory_usage");
            assert_eq!(u["input_tokens"].as_u64(), Some(4200));
            assert_eq!(u["output_tokens"].as_u64(), Some(880));
            assert_eq!(u["model"].as_str(), Some("Gemini 3.8 Pro"));
        }
    }

    #[tokio::test]
    async fn hook_attach_claude_stop_imports_delta_honors_ignore_paths_and_hands_off_to_codex() {
        use ai_memory_hooks::{
            CwdProbes, DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT, HookState, IngestGates,
            IngestRateLimiter, ProjectCacheStore, SessionAgents, SubagentSessionSet,
            WorkstreamState, hook_router, workstream_router,
        };
        use std::sync::Arc;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let data_dir = tmp.path().join("data");
        let server_dir = tmp.path().join("server");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&server_dir).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(repo.join("secrets")).unwrap();

        // Initialize a real git repo so `inspect_repository_fingerprints` succeeds.
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "Test"],
        ] {
            let status = std::process::Command::new("git")
                .args(&args)
                .current_dir(&repo)
                .status()
                .unwrap();
            assert!(status.success());
        }
        fs::write(
            repo.join(".ai-memory.toml"),
            "workspace = \"default\"\nproject = \"desktop-attach\"\n\n[workstream]\nattach_direct_launches = true\nlease_idle_secs = 900\n\n[capture]\nignore_paths = [\"secrets/**\"]\n",
        )
        .unwrap();

        // Spin up an in-process server combining `hook_router` and `workstream_router`.
        let store = ai_memory_store::Store::open(&server_dir).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default".to_string())
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "desktop-attach", None)
            .await
            .unwrap();
        let wiki = ai_memory_wiki::Wiki::new(&server_dir, store.writer.clone())
            .unwrap()
            .with_store_reader(store.reader.clone());
        let sanitizer = ai_memory_core::Sanitizer::builtin();
        let hook_state = HookState {
            ingest_metrics: Arc::new(ai_memory_core::IngestMetrics::default()),
            workspace_id: ws,
            project_id: proj,
            writer: store.writer.clone(),
            reader: store.reader.clone(),
            wiki: wiki.clone(),
            consolidator: None,
            sanitizer: sanitizer.clone(),
            project_cache: Arc::new(tokio::sync::Mutex::new(ProjectCacheStore::default())),
            active_project: ai_memory_core::ActiveProject::new(),
            ingest_semaphore: Arc::new(tokio::sync::Semaphore::new(
                DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT,
            )),
            ingest_gates: IngestGates::default(),
            session_agents: SessionAgents::default(),
            project_briefs: ai_memory_hooks::ProjectBriefs::default(),
            cwd_probes: CwdProbes::default(),
            consolidate_on_session_end: false,
            session_consolidation_notify: None,
            profile_notify: None,
            capture_assistant_enabled: false,
            assistant_excerpt_max_bytes: 2000,
            claim_handoff_on_session_start: true,
            deliver_handoff_on_session_start: true,
            deliver_recovery_on_session_start: true,
            create_handoff_on_session_end: true,
            per_user_slots: false,
            subagent_sessions: Arc::new(tokio::sync::Mutex::new(SubagentSessionSet::default())),
            ingest_rate: Arc::new(tokio::sync::Mutex::new(IngestRateLimiter::new(0.0, 1.0))),
            home_dir: Some(home.to_string_lossy().into_owned()),
            trusted_proxy_identity: false,
            mid_session_routing: ai_memory_core::MidSessionRouting::default(),
            profile: ai_memory_core::profile::ProfileSettings::default(),
            ingest_drop_list: ai_memory_hooks::drop_list::IngestDropList::default(),
            record_tool_names: false,
            skip_wiki_checkpoints: true,
            index_file_paths: false,
        };
        let ws_state = WorkstreamState {
            writer: store.writer.clone(),
            reader: store.reader.clone(),
            sanitizer: sanitizer.clone(),
            wiki,
            data_dir: server_dir.clone(),
            home_dir: Some(home.to_string_lossy().into_owned()),
            trusted_proxy_identity: false,
        };
        let app = hook_router(hook_state).merge(workstream_router(ws_state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_url = format!("http://{addr}");
        let _server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let claude_args = |event: &str| {
            let mut args = antigravity_hook_args(event, &server_url);
            args.agent = "claude-code".to_string();
            args
        };
        // Direct launch: an empty test RuntimeEnv never falls back to the
        // ambient host environment even when cargo runs inside `ai-memory run`.
        let env = RuntimeEnv::with_process_env_for_tests(&[]);
        let session_id = "94e41265-4001-431c-828e-1c54953e596b";
        let bucket = ai_memory_workstream::claude_project_dir_name(&repo);
        let transcript_dir = home.join(".claude/projects").join(bucket);
        fs::create_dir_all(&transcript_dir).unwrap();
        let transcript_path = transcript_dir.join(format!("{session_id}.jsonl"));

        // 1. Direct Claude Desktop `SessionStart` attaches to `default` workstream.
        let mut start_out = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("session-start"),
            serde_json::json!({
                "session_id": session_id,
                "cwd": repo,
                "transcript_path": transcript_path,
            })
            .to_string(),
            &mut start_out,
            |_, _| Ok(()),
            Some(home.clone()),
            env.clone(),
        )
        .await
        .unwrap();
        assert_eq!(
            store
                .reader
                .active_managed_run_native_session_ids()
                .await
                .unwrap(),
            vec![session_id.to_string()],
            "SessionStart must attach the direct Claude session"
        );

        // 2. Write Turn 1 to Claude's JSONL transcript, including a Read of an
        // ignored path (`secrets/api.env`) AND a visible user/assistant exchange,
        // then fire `Stop` (NO `SessionEnd` — simulating an archived desktop tab!).
        let secret_file = repo.join("secrets/api.env");
        let turn1 = [
            serde_json::json!({
                "type": "user",
                "uuid": "rec-1",
                "sessionId": session_id,
                "cwd": repo,
                "message": {"role": "user", "content": "Wire the desktop workstream bridge"}
            }),
            serde_json::json!({
                "type": "assistant",
                "uuid": "rec-2",
                "sessionId": session_id,
                "cwd": repo,
                "message": {
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_ignored_1",
                        "name": "Read",
                        "input": {"file_path": secret_file}
                    }]
                }
            }),
            serde_json::json!({
                "type": "user",
                "uuid": "rec-3",
                "sessionId": session_id,
                "cwd": repo,
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "toolu_ignored_1",
                        "content": "TOP_SECRET_DESKTOP_ENV_VALUE"
                    }]
                }
            }),
            serde_json::json!({
                "type": "assistant",
                "uuid": "rec-4",
                "sessionId": session_id,
                "cwd": repo,
                "message": {"role": "assistant", "content": "Desktop Turn 1 checkpoint ready"}
            }),
        ];
        let mut raw_jsonl = String::new();
        for rec in &turn1 {
            raw_jsonl.push_str(&rec.to_string());
            raw_jsonl.push('\n');
        }
        fs::write(&transcript_path, &raw_jsonl).unwrap();

        let mut stop_out = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("stop"),
            serde_json::json!({
                "session_id": session_id,
                "cwd": repo,
                "transcript_path": transcript_path,
            })
            .to_string(),
            &mut stop_out,
            |_, _| Ok(()),
            Some(home.clone()),
            env.clone(),
        )
        .await
        .unwrap();

        // Append Turn 2 and fire `Stop` again to prove incremental delta cursoring.
        let turn2 = serde_json::json!({
            "type": "user",
            "uuid": "rec-5",
            "sessionId": session_id,
            "cwd": repo,
            "message": {"role": "user", "content": "Now hand off to Codex for the Rust tests"}
        });
        raw_jsonl.push_str(&turn2.to_string());
        raw_jsonl.push('\n');
        fs::write(&transcript_path, &raw_jsonl).unwrap();

        let mut stop2_out = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("stop"),
            serde_json::json!({
                "session_id": session_id,
                "cwd": repo,
                "transcript_path": transcript_path,
            })
            .to_string(),
            &mut stop2_out,
            |_, _| Ok(()),
            Some(home.clone()),
            env.clone(),
        )
        .await
        .unwrap();

        // 3. Simulate idle lease expiry (desktop tab archived without SessionEnd)
        // and open a `Codex` `ai-memory run` in the same checkout!
        let fps = ai_memory_workstream::inspect_repository_fingerprints(&repo).unwrap();
        let recent = store
            .reader
            .recent_workstreams(
                ws,
                proj,
                fps.repo_fingerprint.clone(),
                fps.worktree_fingerprint.clone(),
                5,
            )
            .await
            .unwrap();
        assert_eq!(recent.len(), 1);
        let ws_id = recent[0].workstream_id;
        let status = store
            .reader
            .search_workstream_events(ws_id, String::new(), 50, sanitizer.clone())
            .await
            .unwrap();
        let all_content: String = status
            .iter()
            .map(|e| e.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            all_content.contains("Wire the desktop workstream bridge"),
            "Turn 1 prompt must be in the ledger: {all_content}"
        );
        assert!(
            all_content.contains("Desktop Turn 1 checkpoint ready"),
            "Turn 1 assistant reply must be in the ledger: {all_content}"
        );
        assert!(
            all_content.contains("Now hand off to Codex for the Rust tests"),
            "Turn 2 incremental delta must be in the ledger: {all_content}"
        );
        assert!(
            !all_content.contains("TOP_SECRET_DESKTOP_ENV_VALUE")
                && !all_content.contains("secrets/api.env"),
            "[capture] ignore_paths must strip excluded tool calls and results before upload: {all_content}"
        );

        // The launcher recorded the checkout as the harness spells it, while the
        // hook also resolves it: every macOS temp dir (`/var`) is such a link.
        #[cfg(unix)]
        let codex_cwd = {
            let link = tmp.path().join("repo-link");
            std::os::unix::fs::symlink(&repo, &link).unwrap();
            link
        };
        #[cfg(not(unix))]
        let codex_cwd = repo.clone();

        // Expire the desktop run and prepare a Codex run on the same workstream.
        let codex_prep = store
            .writer
            .prepare_workstream_run_owned_with_unlock(
                ai_memory_store::PrepareWorkstreamRun {
                    scope_by_id: false,
                    workspace_id: ws,
                    project_id: proj,
                    repo_fingerprint: fps.repo_fingerprint.clone(),
                    worktree_fingerprint: fps.worktree_fingerprint.clone(),
                    cwd: codex_cwd.to_string_lossy().into_owned(),
                    agent: AgentKind::Codex,
                    automatic_harness: false,
                    available_agents: Vec::new(),
                    selection: ai_memory_store::WorkstreamSelection::Current,
                    lease_owner: "launcher:codex".into(),
                },
                None,
                true,
            )
            .await
            .unwrap();
        assert_eq!(codex_prep.workstream_id, ws_id);

        // Codex's SessionStart receives the portable startup packet with Claude's turns!
        let run_id_str = codex_prep.run_id.to_string();
        let codex_env =
            RuntimeEnv::with_process_env_for_tests(&[("AI_MEMORY_RUN_ID", &run_id_str)]);
        let mut codex_args = antigravity_hook_args("session-start", &server_url);
        codex_args.agent = "codex".to_string();
        let mut codex_out = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            codex_args,
            serde_json::json!({
                "session_id": "codex-session-1",
                "cwd": codex_cwd,
            })
            .to_string(),
            &mut codex_out,
            |_, _| Ok(()),
            Some(home.clone()),
            codex_env,
        )
        .await
        .unwrap();
        let codex_stdout = String::from_utf8(codex_out).unwrap();
        assert!(
            codex_stdout.contains("Now hand off to Codex for the Rust tests"),
            "Codex startup packet must carry the Claude Desktop turns: {codex_stdout}"
        );
        assert!(
            !codex_stdout.contains("TOP_SECRET_DESKTOP_ENV_VALUE"),
            "Codex startup packet must never contain ignored-path secrets"
        );

        // 4. Now wake up the old idle Claude Desktop session with a `UserPrompt`:
        // it must emit the one-time supersession notice and leave Codex's lease active!
        let mut prompt_out = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("user-prompt"),
            serde_json::json!({
                "session_id": session_id,
                "cwd": repo,
                "prompt": "One more question in the old window",
            })
            .to_string(),
            &mut prompt_out,
            |_, _| Ok(()),
            Some(home.clone()),
            env.clone(),
        )
        .await
        .unwrap();
        let prompt_stdout = String::from_utf8(prompt_out).unwrap();
        assert!(
            prompt_stdout.contains("moved to another session while this session was idle"),
            "waking an idle superseded session must surface the notice: {prompt_stdout}"
        );

        // Second prompt in the same superseded session stays quiet (one-shot dedup).
        let mut prompt2_out = Vec::new();
        run_with_payload_in_home(
            Some(data_dir),
            claude_args("user-prompt"),
            serde_json::json!({
                "session_id": session_id,
                "cwd": repo,
                "prompt": "Follow-up in the old window",
            })
            .to_string(),
            &mut prompt2_out,
            |_, _| Ok(()),
            Some(home),
            env,
        )
        .await
        .unwrap();
        let prompt2_stdout = String::from_utf8(prompt2_out).unwrap();
        assert!(
            !prompt2_stdout.contains("moved to another session while this session was idle"),
            "supersession notice must be emitted only once: {prompt2_stdout}"
        );
        assert_eq!(
            store
                .reader
                .managed_run_status(codex_prep.run_id)
                .await
                .unwrap()
                .unwrap()
                .state,
            "active",
            "the superseded Claude window must leave Codex's active lease intact"
        );
    }

    #[tokio::test]
    async fn antigravity_stop_captures_planner_response_under_double_opt_in_and_scrubs_secrets() {
        use ai_memory_hooks::{
            CwdProbes, DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT, HookState, IngestGates,
            IngestRateLimiter, ProjectCacheStore, SessionAgents, SubagentSessionSet, hook_router,
        };
        use std::sync::Arc;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join(".ai-memory.toml"),
            "workspace = \"default\"\nproject = \"agy-app\"\n",
        )
        .unwrap();

        let start_server = |capture_assistant_enabled: bool| {
            let server_dir = tmp
                .path()
                .join(format!("server-{}", uuid::Uuid::new_v4().simple()));
            let home_for_state = home.clone();
            async move {
                std::fs::create_dir_all(&server_dir).unwrap();
                let store = ai_memory_store::Store::open(&server_dir).unwrap();
                let ws = store
                    .writer
                    .get_or_create_workspace("default".to_owned())
                    .await
                    .unwrap();
                let proj = store
                    .writer
                    .get_or_create_project(ws, "agy-app", None)
                    .await
                    .unwrap();
                let wiki = ai_memory_wiki::Wiki::new(&server_dir, store.writer.clone()).unwrap();
                let sanitizer = ai_memory_core::Sanitizer::builtin();
                let hook_state = HookState {
                    ingest_metrics: Arc::new(ai_memory_core::IngestMetrics::default()),
                    workspace_id: ws,
                    project_id: proj,
                    writer: store.writer.clone(),
                    reader: store.reader.clone(),
                    wiki,
                    consolidator: None,
                    sanitizer,
                    project_cache: Arc::new(tokio::sync::Mutex::new(ProjectCacheStore::default())),
                    active_project: ai_memory_core::ActiveProject::new(),
                    ingest_semaphore: Arc::new(tokio::sync::Semaphore::new(
                        DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT,
                    )),
                    ingest_gates: IngestGates::default(),
                    session_agents: SessionAgents::default(),
                    project_briefs: ai_memory_hooks::ProjectBriefs::default(),
                    cwd_probes: CwdProbes::default(),
                    consolidate_on_session_end: false,
                    session_consolidation_notify: None,
                    profile_notify: None,
                    capture_assistant_enabled,
                    assistant_excerpt_max_bytes: 2_000,
                    claim_handoff_on_session_start: true,
                    deliver_handoff_on_session_start: true,
                    deliver_recovery_on_session_start: true,
                    create_handoff_on_session_end: true,
                    per_user_slots: false,
                    subagent_sessions: Arc::new(tokio::sync::Mutex::new(
                        SubagentSessionSet::default(),
                    )),
                    ingest_rate: Arc::new(tokio::sync::Mutex::new(IngestRateLimiter::new(
                        0.0, 1.0,
                    ))),
                    home_dir: Some(home_for_state.to_string_lossy().into_owned()),
                    trusted_proxy_identity: false,
                    mid_session_routing: ai_memory_core::MidSessionRouting::default(),
                    profile: ai_memory_core::profile::ProfileSettings::default(),
                    ingest_drop_list: ai_memory_hooks::drop_list::IngestDropList::default(),
                    record_tool_names: false,
                    skip_wiki_checkpoints: true,
                    index_file_paths: false,
                };
                let app = hook_router(hook_state)
                    .layer(axum::extract::DefaultBodyLimit::max(10 * 1024 * 1024));
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("http://{}", listener.local_addr().unwrap());
                let handle = tokio::spawn(async move {
                    let _ = axum::serve(listener, app).await;
                });
                (store, url, handle)
            }
        };

        let fake_secret = format!("sk-ant-api03-{}", "Z8y7X6w5".repeat(6));
        let head_pad = "A".repeat(950);
        let mid_pad = "B".repeat(2_000);
        let tail_pad = "C".repeat(400);
        let reply_body =
            format!("REPLY_HEAD {head_pad} {fake_secret} {mid_pad} {tail_pad} REPLY_TAIL");

        // 1. Server ON, client `--capture-assistant` OFF -> stored Stop body is empty.
        let (store_a, url_a, _srv_a) = start_server(true).await;
        let data_a = tmp.path().join("client-off");
        let conv_a = "c1111111-1111-4111-8111-111111111111";
        let sid_a = conv_a.parse::<ai_memory_core::SessionId>().unwrap();
        let tr_a = agy_transcript(&home, conv_a);
        append_user_input(&tr_a, 0, "Audit the login flow");
        std::fs::write(
            &tr_a,
            format!(
                "{}{}\n",
                std::fs::read_to_string(&tr_a).unwrap(),
                serde_json::json!({
                    "step_index": 2,
                    "source": "MODEL",
                    "type": "PLANNER_RESPONSE",
                    "status": "DONE",
                    "thinking": "PRIVATE_THINKING_MUST_NOT_LEAK",
                    "content": reply_body,
                })
            ),
        )
        .unwrap();
        let mut args_off = antigravity_hook_args("stop", &url_a);
        args_off.capture_assistant = false;
        let mut out = Vec::new();
        run_with_payload_in_home(
            Some(data_a.clone()),
            args_off,
            agy_event_payload(
                conv_a,
                &repo,
                &tr_a,
                serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true}),
            ),
            &mut out,
            |_, _| Ok(()),
            Some(home.clone()),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
        let _ = hook_spool::drain_exclusive(
            &hook_spool::spool_dir(&data_a),
            &data_a,
            Duration::from_secs(5),
            Duration::from_secs(5),
            hook_spool::DrainLockWait::NoWait,
            hook_spool::MaxAttempts::new(3),
        )
        .await;
        let obs_a = store_a
            .reader
            .observations_for_session(sid_a)
            .await
            .unwrap();
        let stop_a = obs_a
            .iter()
            .find(|o| o.kind == ai_memory_core::ObservationKind::Stop)
            .expect("Stop observation");
        assert_eq!(stop_a.body, "", "client opt-in off must leave Stop empty");

        // 2. Client `--capture-assistant` ON, server OFF -> stored Stop body is empty.
        let (store_b, url_b, _srv_b) = start_server(false).await;
        let data_b = tmp.path().join("server-off");
        let conv_b = "c2222222-2222-4222-8222-222222222222";
        let sid_b = conv_b.parse::<ai_memory_core::SessionId>().unwrap();
        let tr_b = agy_transcript(&home, conv_b);
        std::fs::copy(&tr_a, &tr_b).unwrap();
        let mut args_on_srv_off = antigravity_hook_args("stop", &url_b);
        args_on_srv_off.capture_assistant = true;
        out.clear();
        run_with_payload_in_home(
            Some(data_b.clone()),
            args_on_srv_off,
            agy_event_payload(
                conv_b,
                &repo,
                &tr_b,
                serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true}),
            ),
            &mut out,
            |_, _| Ok(()),
            Some(home.clone()),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
        let _ = hook_spool::drain_exclusive(
            &hook_spool::spool_dir(&data_b),
            &data_b,
            Duration::from_secs(5),
            Duration::from_secs(5),
            hook_spool::DrainLockWait::NoWait,
            hook_spool::MaxAttempts::new(3),
        )
        .await;
        let obs_b = store_b
            .reader
            .observations_for_session(sid_b)
            .await
            .unwrap();
        let stop_b = obs_b
            .iter()
            .find(|o| o.kind == ai_memory_core::ObservationKind::Stop)
            .expect("Stop observation");
        assert_eq!(stop_b.body, "", "server opt-in off must leave Stop empty");

        // 3. Both ON: first send a non-checkpoint Stop (`fullyIdle: false`), verifying it
        //    captures no reply and does NOT advance `last_reply_step`, then send the real
        //    checkpoint Stop and verify the sanitized 2 KB head+tail excerpt is stored!
        let (store_c, url_c, _srv_c) = start_server(true).await;
        let data_c = tmp.path().join("both-on");
        let conv_c = "c3333333-3333-4333-8333-333333333333";
        let sid_c = conv_c.parse::<ai_memory_core::SessionId>().unwrap();
        let tr_c = agy_transcript(&home, conv_c);
        std::fs::copy(&tr_a, &tr_c).unwrap();

        let mut non_checkpoint_args = antigravity_hook_args("stop", &url_c);
        non_checkpoint_args.capture_assistant = true;
        out.clear();
        run_with_payload_in_home(
            Some(data_c.clone()),
            non_checkpoint_args,
            agy_event_payload(
                conv_c,
                &repo,
                &tr_c,
                serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": false}),
            ),
            &mut out,
            |_, _| Ok(()),
            Some(home.clone()),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
        assert_eq!(
            load_antigravity_transcript_cursor(&antigravity_transcript_cursor_path(
                &data_c, conv_c
            ))
            .last_reply_step,
            None,
            "non-checkpoint Stop must not advance last_reply_step"
        );
        let _ = hook_spool::drain_exclusive(
            &hook_spool::spool_dir(&data_c),
            &data_c,
            Duration::from_secs(5),
            Duration::from_secs(5),
            hook_spool::DrainLockWait::NoWait,
            hook_spool::MaxAttempts::new(3),
        )
        .await;
        let interim_obs = store_c
            .reader
            .observations_for_session(sid_c)
            .await
            .unwrap();
        let interim_stop = interim_obs
            .iter()
            .find(|o| o.kind == ai_memory_core::ObservationKind::Stop)
            .unwrap();
        assert_eq!(interim_stop.body, "");

        // Simulate background task finishing and writing the turn's final PLANNER_RESPONSE
        // before the checkpoint Stop fires.
        std::fs::write(
            &tr_c,
            format!(
                "{}{}\n",
                std::fs::read_to_string(&tr_c).unwrap(),
                serde_json::json!({
                    "step_index": 3,
                    "source": "MODEL",
                    "type": "PLANNER_RESPONSE",
                    "status": "DONE",
                    "thinking": "PRIVATE_THINKING_STEP_3",
                    "content": reply_body,
                })
            ),
        )
        .unwrap();
        let mut checkpoint_args = antigravity_hook_args("stop", &url_c);
        checkpoint_args.capture_assistant = true;
        out.clear();
        run_with_payload_in_home(
            Some(data_c.clone()),
            checkpoint_args,
            agy_event_payload(
                conv_c,
                &repo,
                &tr_c,
                serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true}),
            ),
            &mut out,
            |_, _| Ok(()),
            Some(home),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
        assert_eq!(
            load_antigravity_transcript_cursor(&antigravity_transcript_cursor_path(
                &data_c, conv_c
            ))
            .last_reply_step,
            Some(3),
            "checkpoint Stop must persist last_reply_step after spooling"
        );
        let _ = hook_spool::drain_exclusive(
            &hook_spool::spool_dir(&data_c),
            &data_c,
            Duration::from_secs(5),
            Duration::from_secs(5),
            hook_spool::DrainLockWait::NoWait,
            hook_spool::MaxAttempts::new(3),
        )
        .await;
        let final_obs = store_c
            .reader
            .observations_for_session(sid_c)
            .await
            .unwrap();
        let captured_stop = final_obs
            .iter()
            .find(|o| o.kind == ai_memory_core::ObservationKind::Stop && !o.body.is_empty())
            .expect("checkpoint Stop observation with captured reply");
        assert!(captured_stop.body.starts_with("REPLY_HEAD "));
        assert!(captured_stop.body.ends_with(" REPLY_TAIL"));
        assert!(captured_stop.body.len() <= 2_000);
        assert!(
            !captured_stop.body.contains("sk-ant-api03-")
                && !captured_stop.body.contains("Z8y7X6w5"),
            "secret straddling head cut must be redacted before truncation: {}",
            captured_stop.body
        );
        assert!(captured_stop.body.contains("[REDACTED:"));
        assert!(!captured_stop.body.contains("PRIVATE_THINKING"));
        assert_eq!(
            captured_stop.trust_class,
            ai_memory_core::TrustClass::ModelGenerated
        );
    }

    /// Two queued events leave one slot, so the prompt fits and `Stop` does
    /// not; three fill the test build's spool. A refused `Stop` whose prompt
    /// was queued goes out directly, like any refused event; one whose prompt
    /// was refused too waits for the next `Stop`, which sends both. Either way
    /// each arrives exactly once.
    #[tokio::test]
    async fn antigravity_full_spool_keeps_prompt_and_reply_for_the_next_stop() {
        for (queued, server_up) in [(2, false), (3, false), (2, true), (3, true)] {
            let (live, mut requests) = serve_requests("202 Accepted", "").await;
            let server = if server_up { live } else { dead_server_url() };
            let tmp = tempfile::tempdir().unwrap();
            let (home, workspace) = (tmp.path().join("home"), tmp.path().join("repo"));
            std::fs::create_dir_all(&workspace).unwrap();
            let transcript = agy_transcript(&home, "agy-full");
            append_user_input(&transcript, 0, "kept prompt");
            let reply = r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"kept reply"}"#;
            let prompt_row = std::fs::read_to_string(&transcript).unwrap();
            std::fs::write(&transcript, format!("{prompt_row}{reply}\n")).unwrap();

            let data_dir = tmp.path().join("data");
            let spool = hook_spool::spool_dir(&data_dir);
            std::fs::create_dir_all(&spool).unwrap();
            let backlog: Vec<_> = (0..queued)
                .map(|index| spool.join(format!("{index}.json")))
                .collect();
            for path in &backlog {
                std::fs::write(path, b"{}").unwrap();
            }

            let mut spooled = String::new();
            for _ in 0..3 {
                let mut args = antigravity_hook_args("stop", &server);
                args.capture_assistant = true;
                let stop =
                    serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true});
                run_with_payload_in_home(
                    Some(data_dir.clone()),
                    args,
                    agy_event_payload("agy-full", &workspace, &transcript, stop),
                    &mut Vec::new(),
                    |_, _| Ok(()),
                    Some(home.clone()),
                    RuntimeEnv::from_process(),
                )
                .await
                .unwrap();
                for path in &backlog {
                    let _ = std::fs::remove_file(path);
                }
                for entry in take_spooled_entries(&data_dir) {
                    spooled.push_str(&entry.body);
                }
            }
            let mut direct_stops = 0;
            while let Ok(request) = requests.try_recv() {
                assert!(request.contains("event=stop"), "{request}");
                direct_stops += 1;
            }
            let case = format!("{queued} queued, server up {server_up}");
            // Only the `Stop` that found room for its prompt is sent directly,
            // and only a live server acknowledges it.
            let delivered_directly = usize::from(queued == 2 && server_up);
            assert_eq!(direct_stops, delivered_directly, "{case}");
            assert_eq!(
                spooled.matches("kept prompt").count(),
                1,
                "{case}: {spooled}"
            );
            assert_eq!(
                spooled.matches("kept reply").count() + delivered_directly,
                1,
                "{case}: the reply must arrive exactly once: {spooled}"
            );
        }
    }

    /// A `Stop` refused right after a rewind must not bring back the reply step
    /// of the old transcript, which would hide every reply below it.
    #[tokio::test]
    async fn antigravity_full_spool_after_a_rewind_keeps_the_new_reply() {
        let tmp = tempfile::tempdir().unwrap();
        let (home, workspace) = (tmp.path().join("home"), tmp.path().join("repo"));
        std::fs::create_dir_all(&workspace).unwrap();
        let transcript = agy_transcript(&home, "agy-rewind");
        let data_dir = tmp.path().join("data");
        let spool = hook_spool::spool_dir(&data_dir);
        std::fs::create_dir_all(&spool).unwrap();
        let backlog = [spool.join("0.json"), spool.join("1.json")];

        let mut bodies = Vec::new();
        for (prompt, step, reply, full) in [
            ("old prompt", 9, "old reply", false),
            ("new prompt", 1, "new reply", true),
            ("new prompt", 1, "new reply", false),
        ] {
            std::fs::write(&transcript, "").unwrap();
            append_user_input(&transcript, 0, prompt);
            let row = serde_json::json!({"step_index": step, "source": "MODEL",
                "type": "PLANNER_RESPONSE", "status": "DONE", "content": reply});
            let prompt_row = std::fs::read_to_string(&transcript).unwrap();
            std::fs::write(&transcript, format!("{prompt_row}{row}\n")).unwrap();
            if full {
                // One slot left: the prompt takes it and `Stop` is refused.
                for path in &backlog {
                    std::fs::write(path, b"{}").unwrap();
                }
            }
            let mut args = antigravity_hook_args("stop", &dead_server_url());
            args.capture_assistant = true;
            let stop = serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true});
            run_with_payload_in_home(
                Some(data_dir.clone()),
                args,
                agy_event_payload("agy-rewind", &workspace, &transcript, stop),
                &mut Vec::new(),
                |_, _| Ok(()),
                Some(home.clone()),
                RuntimeEnv::from_process(),
            )
            .await
            .unwrap();
            for path in &backlog {
                let _ = std::fs::remove_file(path);
            }
            let spooled = take_spooled_entries(&data_dir);
            bodies.push(spooled.into_iter().map(|e| e.body).collect::<String>());
        }
        assert!(bodies[0].contains("old reply"), "{bodies:?}");
        assert!(!bodies[1].contains("new reply"), "{bodies:?}");
        assert!(bodies[2].contains("new reply"), "{bodies:?}");
    }

    #[tokio::test]
    async fn antigravity_reply_capture_respects_transcript_containment_allowlist_and_spool_rollback()
     {
        let tmp = tempfile::tempdir().unwrap();
        let (home, workspace) = (tmp.path().join("home"), tmp.path().join("repo"));
        std::fs::create_dir_all(&workspace).unwrap();

        let foreign = agy_transcript(&tmp.path().join("outside"), "agy-a");
        std::fs::write(
            &foreign,
            "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"content\":\"OUTSIDE_HOME_SECRET\"}\n",
        )
        .unwrap();
        let other_conv = agy_transcript(&home, "agy-b");
        std::fs::write(
            &other_conv,
            "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"content\":\"OTHER_CONV_SECRET\"}\n",
        )
        .unwrap();
        let arbitrary = home.join("planted.jsonl");
        std::fs::write(
            &arbitrary,
            "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"content\":\"ARBITRARY_FILE_SECRET\"}\n",
        )
        .unwrap();

        let stop = serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true});
        for (case, forged_path) in [
            ("foreign", &foreign),
            ("other", &other_conv),
            ("arbitrary", &arbitrary),
        ] {
            let data_dir = tmp.path().join(format!("data-{case}"));
            let mut args = antigravity_hook_args("stop", &dead_server_url());
            args.capture_assistant = true;
            let mut stdout = Vec::new();
            run_with_payload_in_home(
                Some(data_dir.clone()),
                args,
                agy_event_payload("agy-a", &workspace, forged_path, stop.clone()),
                &mut stdout,
                |_, _| Ok(()),
                Some(home.clone()),
                RuntimeEnv::from_process(),
            )
            .await
            .unwrap();
            let entries = read_spooled_entries(&hook_spool::spool_dir(&data_dir));
            assert_eq!(entries.len(), 1, "{case}");
            assert!(
                !entries[0].url.contains("capture_assistant=1"),
                "{case}: forged transcriptPath must not set capture_assistant=1: {}",
                entries[0].url
            );
            assert!(
                !entries[0].body.contains("_ai_memory_assistant")
                    && !entries[0].body.contains("_SECRET"),
                "{case}: forged transcriptPath must not attach reply: {}",
                entries[0].body
            );
        }

        // Allowlist-excluded repository with `--capture-assistant`: emits nothing and never reads transcript.
        let valid_tr = agy_transcript(&home, "agy-allow");
        append_user_input(&valid_tr, 0, "unmarked prompt");
        std::fs::write(
            &valid_tr,
            format!(
                "{}{}\n",
                std::fs::read_to_string(&valid_tr).unwrap(),
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"unmarked reply"}"#
            ),
        )
        .unwrap();
        let allow_data = tmp.path().join("data-allowlist");
        let mut allow_args = antigravity_hook_args("stop", &dead_server_url());
        allow_args.capture_assistant = true;
        allow_args.capture_mode = Some(crate::cli::CaptureModeArg::Allowlist);
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(allow_data.clone()),
            allow_args,
            agy_event_payload("agy-allow", &workspace, &valid_tr, stop.clone()),
            &mut stdout,
            |_, _| Ok(()),
            Some(home.clone()),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
        assert_eq!(
            hook_spool::spool_len(&hook_spool::spool_dir(&allow_data)),
            0
        );
        assert!(
            !antigravity_transcript_cursor_path(&allow_data, "agy-allow").exists(),
            "allowlist-excluded repo must not touch transcript cursor"
        );

        // Spool-failure rollback: PreInvocation spools the prompt, then blocking `hook-spool`
        // causes Stop's `enqueue_with_config` to fail; `last_reply_step` must remain `None`
        // until `hook-spool` is unblocked and Stop succeeds on retry!
        let rollback_data = tmp.path().join("data-rollback");
        let rollback_spool = hook_spool::spool_dir(&rollback_data);
        run_with_payload_in_home(
            Some(rollback_data.clone()),
            antigravity_hook_args("pre-invocation", &dead_server_url()),
            agy_event_payload(
                "agy-allow",
                &workspace,
                &valid_tr,
                serde_json::json!({"invocationNum": 0}),
            ),
            &mut stdout,
            |_, _| Ok(()),
            Some(home.clone()),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
        let _ = take_spooled_entries(&rollback_data);
        std::fs::remove_dir_all(&rollback_spool).unwrap();
        std::fs::write(&rollback_spool, b"blocked").unwrap();

        let mut fail_args = antigravity_hook_args("stop", &dead_server_url());
        fail_args.capture_assistant = true;
        run_with_payload_in_home(
            Some(rollback_data.clone()),
            fail_args,
            agy_event_payload("agy-allow", &workspace, &valid_tr, stop.clone()),
            &mut stdout,
            |_, _| Ok(()),
            Some(home.clone()),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
        let rolled_back = load_antigravity_transcript_cursor(&antigravity_transcript_cursor_path(
            &rollback_data,
            "agy-allow",
        ));
        assert_eq!(
            rolled_back.last_reply_step, None,
            "failed Stop spool must not persist last_reply_step"
        );

        std::fs::remove_file(&rollback_spool).unwrap();
        let mut retry_args = antigravity_hook_args("stop", &dead_server_url());
        retry_args.capture_assistant = true;
        run_with_payload_in_home(
            Some(rollback_data.clone()),
            retry_args,
            agy_event_payload("agy-allow", &workspace, &valid_tr, stop),
            &mut stdout,
            |_, _| Ok(()),
            Some(home),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
        let retried_entries = read_spooled_entries(&rollback_spool);
        assert_eq!(retried_entries.len(), 1);
        assert!(retried_entries[0].url.contains("capture_assistant=1"));
        assert!(retried_entries[0].body.contains("unmarked reply"));
        assert_eq!(
            load_antigravity_transcript_cursor(&antigravity_transcript_cursor_path(
                &rollback_data,
                "agy-allow"
            ))
            .last_reply_step,
            Some(1)
        );
    }

    #[tokio::test]
    async fn oversized_12_mib_post_tool_use_spools_compactly_matches_direct_hook_and_scrubs_straddling_secrets()
     {
        use ai_memory_hooks::{
            CwdProbes, DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT, HookState, IngestGates,
            IngestRateLimiter, ProjectCacheStore, SessionAgents, SubagentSessionSet, hook_router,
        };
        use std::sync::Arc;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join("secrets")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            repo.join(".ai-memory.toml"),
            "workspace = \"default\"\nproject = \"spool-compact-app\"\n\n[capture]\nignore_paths = [\"secrets/**\"]\n",
        )
        .unwrap();
        let repo_str = repo.to_string_lossy().into_owned();

        let start_server = || {
            let server_dir = tmp
                .path()
                .join(format!("srv-{}", uuid::Uuid::new_v4().simple()));
            let home_for_state = home.clone();
            async move {
                std::fs::create_dir_all(&server_dir).unwrap();
                let store = ai_memory_store::Store::open(&server_dir).unwrap();
                let ws = store
                    .writer
                    .get_or_create_workspace("default".to_owned())
                    .await
                    .unwrap();
                let proj = store
                    .writer
                    .get_or_create_project(ws, "spool-compact-app", None)
                    .await
                    .unwrap();
                let wiki = ai_memory_wiki::Wiki::new(&server_dir, store.writer.clone()).unwrap();
                let ingest_metrics = Arc::new(ai_memory_core::IngestMetrics::default());
                let hook_state = HookState {
                    ingest_metrics: ingest_metrics.clone(),
                    workspace_id: ws,
                    project_id: proj,
                    writer: store.writer.clone(),
                    reader: store.reader.clone(),
                    wiki,
                    consolidator: None,
                    sanitizer: ai_memory_core::Sanitizer::builtin(),
                    project_cache: Arc::new(tokio::sync::Mutex::new(ProjectCacheStore::default())),
                    active_project: ai_memory_core::ActiveProject::new(),
                    ingest_semaphore: Arc::new(tokio::sync::Semaphore::new(
                        DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT,
                    )),
                    ingest_gates: IngestGates::default(),
                    session_agents: SessionAgents::default(),
                    project_briefs: ai_memory_hooks::ProjectBriefs::default(),
                    cwd_probes: CwdProbes::default(),
                    consolidate_on_session_end: false,
                    session_consolidation_notify: None,
                    profile_notify: None,
                    capture_assistant_enabled: false,
                    assistant_excerpt_max_bytes: 2_000,
                    claim_handoff_on_session_start: false,
                    deliver_handoff_on_session_start: false,
                    deliver_recovery_on_session_start: false,
                    create_handoff_on_session_end: false,
                    per_user_slots: false,
                    subagent_sessions: Arc::new(tokio::sync::Mutex::new(
                        SubagentSessionSet::default(),
                    )),
                    ingest_rate: Arc::new(tokio::sync::Mutex::new(IngestRateLimiter::new(
                        0.0, 1.0,
                    ))),
                    home_dir: Some(home_for_state.to_string_lossy().into_owned()),
                    trusted_proxy_identity: false,
                    mid_session_routing: ai_memory_core::MidSessionRouting::default(),
                    profile: ai_memory_core::profile::ProfileSettings::default(),
                    ingest_drop_list: ai_memory_hooks::drop_list::IngestDropList::default(),
                    record_tool_names: false,
                    skip_wiki_checkpoints: true,
                    index_file_paths: true,
                };
                let ingest = hook_state.ingest_semaphore.clone();
                let app = hook_router(hook_state)
                    .layer(axum::extract::DefaultBodyLimit::max(10 * 1024 * 1024));
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("http://{}", listener.local_addr().unwrap());
                let handle = tokio::spawn(async move {
                    let _ = axum::serve(listener, app).await;
                });
                (store, ingest_metrics, ingest, url, handle)
            }
        };

        let (spool_store, spool_metrics, _, spool_url, _srv1) = start_server().await;
        let (direct_store, direct_metrics, direct_ingest, direct_url, _srv2) = start_server().await;

        let api_secret_core = "K9j8H7g6F5d4S3a2Q1w0E9r8T7y6U5i4O3p2";
        let api_key = format!("sk-ant-api03-{api_secret_core}");
        let pem_body = "MIIEpAIBAAKCAQEA9StraddlingPemSecretBodyAt4KiBCut0123456789abcdef";
        let pem_block =
            format!("-----BEGIN RSA PRIVATE KEY-----\n{pem_body}\n-----END RSA PRIVATE KEY-----");
        let mut straddling_12m = "L".repeat(1_930);
        straddling_12m.push(' ');
        straddling_12m.push_str(&api_key);
        straddling_12m.push(' ');
        let pad = 4_084usize.saturating_sub(straddling_12m.len());
        straddling_12m.push_str(&"M".repeat(pad));
        straddling_12m.push('\n');
        straddling_12m.push_str(&pem_block);
        straddling_12m.push_str(&"\nN".repeat(6 * 1024 * 1024));

        let plain_12m = "output-line-0123456789abcdef\n".repeat(440_000); // > 12 MiB
        assert!(plain_12m.len() > 12 * 1024 * 1024);

        let sample_file = format!("{repo_str}/src/sample.json");
        let pdf_file = format!("{repo_str}/src/spec.pdf");
        let gen_file = format!("{repo_str}/src/generated.rs");
        let secret_file = format!("{repo_str}/secrets/prod.env");
        let kiro_file = format!("{repo_str}/src/kiro.txt");

        // Excluded bashEditDiff path must still be dropped before reaching spool!
        let excluded_data = tmp.path().join("client-excluded");
        let excluded_bash = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "session_id": "sess-excluded",
            "tool_use_id": "toolu_excl",
            "cwd": repo_str,
            "tool_name": "Bash",
            "tool_input": {"command": "make generate"},
            "tool_response": {
                "stdout": plain_12m,
                "stderr": "",
                "bashEditDiff": {
                    "changedFiles": [secret_file],
                    "files": [{"filePath": secret_file, "hunks": [{"lines": ["+TOKEN=1"]}]}],
                }
            }
        });
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(excluded_data.clone()),
            HookArgs {
                event: "post-tool-use".into(),
                agent: "claude-code".into(),
                server_url: spool_url.clone(),
                auth_token: None,
                project_strategy: None,
                capture_assistant: false,
                capture_mode: None,
                check_capture: false,
                expected_profile: None,
                chain_command_b64: None,
            },
            excluded_bash.to_string(),
            &mut stdout,
            |_, _| Ok(()),
            Some(home.clone()),
            RuntimeEnv::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            hook_spool::spool_len(&hook_spool::spool_dir(&excluded_data)),
            0,
            "excluded bashEditDiff path must drop before spooling"
        );

        // `direct_json` carries the exact same prefix and structure within
        // Axum's 2 MiB single-request Json extractor limit (1.5 MiB >> 4 KiB
        // and > 1 MiB) so live `POST /hook` commits the reference SQLite
        // observation row, while the native hook client receives the full >12 MiB
        // payload!
        let straddling_ref = &straddling_12m[..1_500_000];
        let plain_ref = &plain_12m[..1_500_000];
        let b64_12m = "B".repeat(12 * 1024 * 1024 + 1024);
        let b64_ref = &b64_12m[..1_500_000];

        let cases: Vec<(&str, &str, serde_json::Value, serde_json::Value)> = vec![
            (
                "claude-code",
                "sess-claude-read-text",
                serde_json::json!({
                    "hook_event_name": "PostToolUse",
                    "session_id": "sess-claude-read-text",
                    "tool_use_id": "toolu_read_straddle",
                    "cwd": repo_str,
                    "tool_name": "Read",
                    "tool_input": {"file_path": sample_file},
                    "tool_response": {
                        "type": "text",
                        "file": {"filePath": sample_file, "content": straddling_12m}
                    }
                }),
                serde_json::json!({
                    "hook_event_name": "PostToolUse",
                    "session_id": "sess-claude-read-text",
                    "tool_use_id": "toolu_read_straddle",
                    "cwd": repo_str,
                    "tool_name": "Read",
                    "tool_input": {"file_path": sample_file},
                    "tool_response": {
                        "type": "text",
                        "file": {"filePath": sample_file, "content": straddling_ref}
                    }
                }),
            ),
            (
                "claude-code",
                "sess-claude-read-pdf",
                serde_json::json!({
                    "hook_event_name": "PostToolUse",
                    "session_id": "sess-claude-read-pdf",
                    "tool_use_id": "toolu_read_pdf",
                    "cwd": repo_str,
                    "tool_name": "Read",
                    "tool_input": {"file_path": pdf_file},
                    "tool_response": {
                        "type": "pdf",
                        "file": {"filePath": pdf_file, "base64": b64_12m}
                    }
                }),
                serde_json::json!({
                    "hook_event_name": "PostToolUse",
                    "session_id": "sess-claude-read-pdf",
                    "tool_use_id": "toolu_read_pdf",
                    "cwd": repo_str,
                    "tool_name": "Read",
                    "tool_input": {"file_path": pdf_file},
                    "tool_response": {
                        "type": "pdf",
                        "file": {"filePath": pdf_file, "base64": b64_ref}
                    }
                }),
            ),
            (
                "claude-code",
                "sess-claude-bash-ok",
                serde_json::json!({
                    "hook_event_name": "PostToolUse",
                    "session_id": "sess-claude-bash-ok",
                    "tool_use_id": "toolu_bash_ok",
                    "cwd": repo_str,
                    "tool_name": "Bash",
                    "tool_input": {"command": "make generate"},
                    "tool_response": {
                        "stdout": plain_12m,
                        "stderr": "",
                        "bashEditDiff": {
                            "changedFiles": [gen_file],
                            "files": [{"filePath": gen_file, "hunks": [{"lines": ["+fn gen() {}".repeat(100_000)]}]}],
                        }
                    }
                }),
                serde_json::json!({
                    "hook_event_name": "PostToolUse",
                    "session_id": "sess-claude-bash-ok",
                    "tool_use_id": "toolu_bash_ok",
                    "cwd": repo_str,
                    "tool_name": "Bash",
                    "tool_input": {"command": "make generate"},
                    "tool_response": {
                        "stdout": plain_ref,
                        "stderr": "",
                        "bashEditDiff": {
                            "changedFiles": [gen_file],
                            "files": [{"filePath": gen_file, "hunks": [{"lines": ["+fn gen() {}".repeat(10_000)]}]}],
                        }
                    }
                }),
            ),
            (
                "gemini-cli",
                "sess-gemini-after-tool",
                serde_json::json!({
                    "session_id": "sess-gemini-after-tool",
                    "cwd": repo_str,
                    "tool_name": "run_shell_command",
                    "tool_input": {"command": "cargo test"},
                    "tool_response": {
                        "llmContent": plain_12m,
                        "returnDisplay": {"diff": "D".repeat(4 * 1024 * 1024)},
                        "error": {"message": "command failed", "type": "EXECUTION_FAILED"}
                    }
                }),
                serde_json::json!({
                    "session_id": "sess-gemini-after-tool",
                    "cwd": repo_str,
                    "tool_name": "run_shell_command",
                    "tool_input": {"command": "cargo test"},
                    "tool_response": {
                        "llmContent": plain_ref,
                        "returnDisplay": {"diff": "D".repeat(256 * 1024)},
                        "error": {"message": "command failed", "type": "EXECUTION_FAILED"}
                    }
                }),
            ),
            (
                "cline",
                "sess-cline-fail",
                serde_json::json!({
                    "taskId": "sess-cline-fail",
                    "workspaceRoots": [repo_str],
                    "tool_result": {
                        "name": "execute_command",
                        "id": "cline_call_7",
                        "input": {"command": "npm test"},
                        "output": "",
                        "error": format!("FAIL: {plain_12m}")
                    }
                }),
                serde_json::json!({
                    "taskId": "sess-cline-fail",
                    "workspaceRoots": [repo_str],
                    "tool_result": {
                        "name": "execute_command",
                        "id": "cline_call_7",
                        "input": {"command": "npm test"},
                        "output": "",
                        "error": format!("FAIL: {plain_ref}")
                    }
                }),
            ),
            (
                "kiro-cli",
                "sess-kiro-generic-obj",
                serde_json::json!({
                    "session_id": "sess-kiro-generic-obj",
                    "cwd": repo_str,
                    "tool_name": "fs_read",
                    "tool_input": {"path": kiro_file},
                    "tool_response": {
                        "success": false,
                        "raw_dump": plain_12m
                    }
                }),
                serde_json::json!({
                    "session_id": "sess-kiro-generic-obj",
                    "cwd": repo_str,
                    "tool_name": "fs_read",
                    "tool_input": {"path": kiro_file},
                    "tool_response": {
                        "success": false,
                        "raw_dump": plain_ref
                    }
                }),
            ),
        ];

        let http = reqwest::Client::new();
        for (idx, (agent, native_sid, raw_12m, mut direct_json)) in cases.into_iter().enumerate() {
            assert!(
                raw_12m.to_string().len() > 12 * 1024 * 1024,
                "fixture {agent}/{native_sid} must exceed 12 MiB"
            );
            let client_data = tmp.path().join(format!("client-{idx}"));
            let mut out = Vec::new();
            run_with_payload_in_home(
                Some(client_data.clone()),
                HookArgs {
                    event: "post-tool-use".into(),
                    agent: agent.into(),
                    server_url: spool_url.clone(),
                    auth_token: None,
                    project_strategy: None,
                    capture_assistant: false,
                    capture_mode: None,
                    check_capture: false,
                    expected_profile: None,
                    chain_command_b64: None,
                },
                raw_12m.to_string(),
                &mut out,
                |_, _| Ok(()),
                Some(home.clone()),
                RuntimeEnv::default(),
            )
            .await
            .unwrap();

            let spool_path = hook_spool::spool_dir(&client_data);
            let spooled_files: Vec<_> = std::fs::read_dir(&spool_path)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
                .collect();
            assert_eq!(
                spooled_files.len(),
                1,
                "case {agent}/{native_sid} must spool 1 entry"
            );
            let spool_bytes = std::fs::read(spooled_files[0].path()).unwrap();
            assert!(
                spool_bytes.len() < 32 * 1024,
                "case {agent}/{native_sid} spool entry must be < 32 KiB, got {} B",
                spool_bytes.len()
            );
            let spool_text = String::from_utf8_lossy(&spool_bytes);
            assert!(
                !spool_text.contains(api_secret_core)
                    && !spool_text.contains("sk-ant-api03-")
                    && !spool_text.contains(pem_body)
                    && !spool_text.contains("BEGIN RSA PRIVATE KEY"),
                "spool file leaked straddling secret in {agent}/{native_sid}"
            );

            // Build the direct-POST equivalent with the same client-attached
            // `_ai_memory_capture` and `_ai_memory_file` metadata fields, but
            // with the full uncompacted >12 MiB tool_response!
            let spooled_entry: hook_spool::SpoolEntry =
                serde_json::from_slice(&spool_bytes).unwrap();
            let spooled_json: serde_json::Value =
                serde_json::from_str(&spooled_entry.body).unwrap();
            if native_sid == "sess-claude-read-text" {
                assert_eq!(
                    spooled_json
                        .get(FILE_FIELD_KEY)
                        .and_then(|v| v.get("path"))
                        .and_then(|v| v.as_str()),
                    Some("src/sample.json"),
                    "_ai_memory_file must survive compaction"
                );
            }
            for meta_key in ["_ai_memory_capture", FILE_FIELD_KEY] {
                if let Some(v) = spooled_json.get(meta_key) {
                    direct_json[meta_key] = v.clone();
                }
            }
            let query_part = spooled_entry
                .url
                .split_once("/hook?")
                .map(|(_, q)| q)
                .unwrap();
            let direct_resp = http
                .post(format!("{direct_url}/hook?{query_part}"))
                .header(ai_memory_hooks::CLIENT_MARKER_HEADER, "test")
                .json(&direct_json)
                .send()
                .await
                .unwrap();
            assert_eq!(direct_resp.status(), reqwest::StatusCode::ACCEPTED);

            // Drain spooled entry via `/hook/batch` to the normal 10-MiB-limit server.
            let drain_outcome = hook_spool::drain_until_quiescent(
                &spool_path,
                &client_data,
                Duration::from_secs(10),
                Duration::from_secs(5),
                hook_spool::DrainLockWait::Bounded(Duration::from_secs(5)),
                hook_spool::MaxAttempts::new(3),
            )
            .await
            .unwrap();
            match drain_outcome {
                hook_spool::LockedDrainResult::Drained(res) => {
                    assert_eq!(res.sent, 1, "case {agent}/{native_sid}");
                    assert_eq!(res.remaining, 0, "case {agent}/{native_sid}");
                    assert_eq!(res.dropped, 0, "case {agent}/{native_sid}");
                }
                other => panic!("unexpected drain outcome: {other:?}"),
            }

            let canonical_sid = ai_memory_core::SessionId::from_native(native_sid);
            let direct_obs = {
                // A direct /hook can commit the observation before recording
                // file-path metrics. Its worker holds a permit through both.
                let _idle = tokio::time::timeout(
                    Duration::from_secs(5),
                    direct_ingest.acquire_many(DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT as u32),
                )
                .await
                .expect("direct hook worker did not finish")
                .unwrap();
                let mut found = direct_store
                    .reader
                    .observations_for_session(canonical_sid)
                    .await
                    .unwrap();
                assert_eq!(found.len(), 1, "direct obs missing for {native_sid}");
                found.remove(0)
            };
            let spooled_obs = {
                let mut found = spool_store
                    .reader
                    .observations_for_session(canonical_sid)
                    .await
                    .unwrap();
                assert_eq!(found.len(), 1, "spooled obs missing for {native_sid}");
                found.remove(0)
            };

            assert_eq!(spooled_obs.title, direct_obs.title, "{agent}/{native_sid}");
            assert_eq!(spooled_obs.kind, direct_obs.kind, "{agent}/{native_sid}");
            assert_eq!(spooled_obs.body, direct_obs.body, "{agent}/{native_sid}");
            assert!(
                !spooled_obs.body.contains(api_secret_core)
                    && !spooled_obs.body.contains("sk-ant-api03-")
                    && !spooled_obs.body.contains(pem_body)
                    && !spooled_obs.body.contains("BEGIN RSA PRIVATE KEY"),
                "SQLite observation body leaked straddling secret in {agent}/{native_sid}"
            );
            if matches!(
                native_sid,
                "sess-gemini-after-tool" | "sess-cline-fail" | "sess-kiro-generic-obj"
            ) {
                assert!(
                    spooled_obs.body.contains("outcome: error"),
                    "expected error outcome in {}: {}",
                    native_sid,
                    spooled_obs.body
                );
            }
            if native_sid == "sess-claude-read-text" {
                assert!(
                    spooled_obs
                        .body
                        .contains("tool_call_id: toolu_read_straddle")
                );
            }
        }
        assert_eq!(
            spool_metrics.snapshot().file_paths(),
            direct_metrics.snapshot().file_paths(),
            "file-path indexing outcomes must match direct /hook"
        );
    }

    /// The run boundary gets the symlink-free checkout beside the run id, and
    /// only when the reported spelling differs.
    #[cfg(unix)]
    #[test]
    fn managed_run_suffix_adds_the_resolved_checkout_only_when_it_differs() {
        const RUN_ID: &str = "0190d3b8-7c1a-7000-8000-000000000001";
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().canonicalize().unwrap().join("real");
        let link = real.with_file_name("link");
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let real = real.to_str().unwrap();
        let suffix = |run: Option<&str>, cwd: Option<&str>| {
            managed_run_query_suffix_with(|_| run.map(str::to_owned), cwd)
        };
        let plain = format!("&managed_run={RUN_ID}");
        assert_eq!(
            suffix(Some(RUN_ID), link.to_str()),
            format!("{plain}&managed_cwd={}", url_encode(real))
        );
        for unchanged in [Some(real), Some("/no/such/checkout"), None] {
            assert_eq!(suffix(Some(RUN_ID), unchanged), plain, "{unchanged:?}");
        }
        assert_eq!(
            suffix(None, link.to_str()),
            "",
            "a direct launch sends neither"
        );
    }

    #[tokio::test]
    async fn empty_test_runtime_env_never_leaks_ambient_launcher_variables() {
        const SUBPROCESS_MARKER: &str = "AI_MEMORY_TEST_AMBIENT_ISOLATION_CHILD";
        const RUN_ID: &str = "0195f4a0-1111-7222-8333-444455556666";

        if std::env::var_os(SUBPROCESS_MARKER).is_none() {
            let child_env_dir = ai_memory_test_support::tempdir_outside_any_checkout();
            let child_home = child_env_dir.path().join("home");
            let child_claude = child_home.join(".claude");
            fs::create_dir_all(&child_claude).unwrap();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "empty_test_runtime_env_never_leaks_ambient_launcher_variables",
                    "--nocapture",
                ])
                .env(SUBPROCESS_MARKER, "1")
                .env("HOME", &child_home)
                .env("USERPROFILE", &child_home)
                .env("AI_MEMORY_HOME", &child_home)
                .env("CLAUDE_CONFIG_DIR", &child_claude)
                .env(MANAGED_RUN_ENV, RUN_ID)
                .env(SESSION_ORIGIN_ENV, "automation")
                .env(AUTO_HANDOFF_ENV, "0")
                .env("CLAUDE_PLUGIN_ROOT", "/tmp/claude-plugin")
                .env(
                    super::super::plugin_origin::HOOK_ORIGIN_ENV,
                    "claude-code-plugin",
                )
                .output()
                .expect("spawn ambient env isolation child");
            assert!(
                out.status.success(),
                "child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            return;
        }

        // 1. Positive control: `RuntimeEnv::from_process()` captures all four
        //    ambient process environment variables for production `run_with_payload`.
        let from_proc = RuntimeEnv::from_process();
        assert_eq!(
            from_proc
                .var_os(MANAGED_RUN_ENV)
                .and_then(|v| v.into_string().ok())
                .as_deref(),
            Some(RUN_ID),
        );
        assert_eq!(
            from_proc
                .var_os(SESSION_ORIGIN_ENV)
                .and_then(|v| v.into_string().ok())
                .as_deref(),
            Some("automation"),
        );
        assert_eq!(
            from_proc
                .var_os(AUTO_HANDOFF_ENV)
                .and_then(|v| v.into_string().ok())
                .as_deref(),
            Some("0"),
        );
        assert_eq!(
            from_proc
                .var_os("CLAUDE_PLUGIN_ROOT")
                .and_then(|v| v.into_string().ok())
                .as_deref(),
            Some("/tmp/claude-plugin"),
        );

        // 2. Empty test RuntimeEnv reports none of them and `run_with_payload_in_home`
        //    never leaks any of them from `std::env`.
        let isolated = RuntimeEnv::with_process_env_for_tests(&[]);
        for key in [
            MANAGED_RUN_ENV,
            SESSION_ORIGIN_ENV,
            AUTO_HANDOFF_ENV,
            "CLAUDE_PLUGIN_ROOT",
            super::super::plugin_origin::HOOK_ORIGIN_ENV,
        ] {
            assert!(
                isolated.var_os(key).is_none(),
                "empty test RuntimeEnv leaked {key}"
            );
        }

        let tmp = ai_memory_test_support::tempdir_outside_any_checkout();
        let home = tmp.path().join("home");
        let data_isolated = tmp.path().join("data-isolated");
        let data_proc = tmp.path().join("data-proc");
        let repo = tmp.path().join("repo");
        let repo_no_settings = tmp.path().join("repo-no-settings");
        fs::create_dir_all(repo.join(".claude")).unwrap();
        fs::create_dir_all(&repo_no_settings).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(
            repo.join(".ai-memory.toml"),
            "workspace = \"default\"\nproject = \"p1\"\n",
        )
        .unwrap();
        fs::write(
            repo_no_settings.join(".ai-memory.toml"),
            "workspace = \"default\"\nproject = \"p2\"\n",
        )
        .unwrap();
        // Install a project-local Claude settings hook on `repo` so a plugin
        // invocation (`AI_MEMORY_HOOK_ORIGIN=claude-code-plugin`) is dropped as
        // a duplicate while an ordinary settings invocation is admitted.
        fs::write(
            repo.join(".claude/settings.local.json"),
            r#"{"hooks":{"PostToolUse":[{"matcher":"","hooks":[{"type":"command","command":"ai-memory hook --event post-tool-use --agent claude-code --server-url http://127.0.0.1:49374"}]}]}}"#,
        )
        .unwrap();

        let make_args = || HookArgs {
            event: "post-tool-use".into(),
            agent: "claude-code".into(),
            server_url: dead_server_url(),
            auth_token: None,
            project_strategy: None,
            capture_assistant: false,
            capture_mode: None,
            check_capture: false,
            expected_profile: None,
            chain_command_b64: None,
        };

        let payload_in = |cwd: &Path| {
            serde_json::json!({
                "session_id": "sess-isolated-1",
                "cwd": cwd,
                "hook_event_name": "PostToolUse",
                "tool_name": "Read",
                "tool_input": {"file_path": "README.md"},
            })
            .to_string()
        };

        run_with_payload_in_home(
            Some(data_proc.clone()),
            make_args(),
            payload_in(&repo),
            &mut Vec::new(),
            |_, _| Ok(()),
            Some(home.clone()),
            RuntimeEnv::from_process(),
        )
        .await
        .unwrap();
        assert_eq!(
            hook_spool::spool_len(&hook_spool::spool_dir(&data_proc)),
            0,
            "RuntimeEnv::from_process() must honour ambient plugin origin"
        );

        run_with_payload_in_home(
            Some(data_isolated.clone()),
            make_args(),
            payload_in(&repo),
            &mut Vec::new(),
            |_, _| Ok(()),
            Some(home.clone()),
            isolated,
        )
        .await
        .unwrap();
        let isolated_entries = read_spooled_entries(&hook_spool::spool_dir(&data_isolated));
        assert_eq!(
            isolated_entries.len(),
            1,
            "isolated test RuntimeEnv must not leak ambient plugin origin"
        );
        let url = &isolated_entries[0].url;
        assert!(!url.contains("managed_run="), "leaked managed_run: {url}");
        assert!(
            !url.contains("session_origin="),
            "leaked session_origin: {url}"
        );
        assert!(!url.contains("auto_handoff="), "leaked auto_handoff: {url}");

        // And with `RuntimeEnv::from_process()` on `repo_no_settings`, all three
        // query parameters are populated as expected in production.
        let data_proc_admitted = tmp.path().join("data-proc-admitted");
        run_with_payload_in_home(
            Some(data_proc_admitted.clone()),
            make_args(),
            payload_in(&repo_no_settings),
            &mut Vec::new(),
            |_, _| Ok(()),
            Some(home),
            from_proc,
        )
        .await
        .unwrap();
        let proc_entries = read_spooled_entries(&hook_spool::spool_dir(&data_proc_admitted));
        assert_eq!(proc_entries.len(), 1);
        let proc_url = &proc_entries[0].url;
        assert!(
            proc_url.contains(&format!("managed_run={RUN_ID}")),
            "{proc_url}"
        );
        assert!(proc_url.contains("session_origin=automation"), "{proc_url}");
        assert!(proc_url.contains("auto_handoff=0"), "{proc_url}");
    }

    #[derive(Clone)]
    struct FailFinishOnce {
        seen: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        fail_at: usize,
        failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    async fn fail_finish_once(
        axum::extract::State(state): axum::extract::State<FailFinishOnce>,
        request: axum::extract::Request,
        next: axum::middleware::Next,
    ) -> axum::response::Response {
        use axum::response::IntoResponse as _;
        use std::sync::atomic::Ordering;
        if request.uri().path().ends_with("/finish") {
            let seen = state.seen.fetch_add(1, Ordering::SeqCst) + 1;
            if seen == state.fail_at && !state.failed.swap(true, Ordering::SeqCst) {
                return axum::http::StatusCode::TOO_MANY_REQUESTS.into_response();
            }
        }
        next.run(request).await
    }

    #[tokio::test]
    async fn hook_attach_claude_stop_and_session_end_catch_up_over_4096_events() {
        use ai_memory_hooks::{
            CwdProbes, DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT, HookState, IngestGates,
            IngestRateLimiter, ProjectCacheStore, SessionAgents, SubagentSessionSet,
            WorkstreamState, hook_router, workstream_router,
        };
        use std::sync::Arc;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let data_dir = tmp.path().join("data");
        let server_dir = tmp.path().join("server");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&server_dir).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(repo.join("secrets")).unwrap();

        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "Test"],
        ] {
            let status = std::process::Command::new("git")
                .args(&args)
                .current_dir(&repo)
                .status()
                .unwrap();
            assert!(status.success());
        }
        fs::write(
            repo.join(".ai-memory.toml"),
            "workspace = \"default\"\nproject = \"desktop-paged\"\n\n[workstream]\nattach_direct_launches = true\nlease_idle_secs = 900\n\n[capture]\nignore_paths = [\"secrets/**\"]\n",
        )
        .unwrap();

        let store = ai_memory_store::Store::open(&server_dir).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default".to_string())
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "desktop-paged", None)
            .await
            .unwrap();
        let wiki = ai_memory_wiki::Wiki::new(&server_dir, store.writer.clone())
            .unwrap()
            .with_store_reader(store.reader.clone());
        let sanitizer = ai_memory_core::Sanitizer::builtin();
        let hook_state = HookState {
            ingest_metrics: Arc::new(ai_memory_core::IngestMetrics::default()),
            workspace_id: ws,
            project_id: proj,
            writer: store.writer.clone(),
            reader: store.reader.clone(),
            wiki: wiki.clone(),
            consolidator: None,
            sanitizer: sanitizer.clone(),
            project_cache: Arc::new(tokio::sync::Mutex::new(ProjectCacheStore::default())),
            active_project: ai_memory_core::ActiveProject::new(),
            ingest_semaphore: Arc::new(tokio::sync::Semaphore::new(
                DEFAULT_HOOK_INGEST_MAX_IN_FLIGHT,
            )),
            ingest_gates: IngestGates::default(),
            session_agents: SessionAgents::default(),
            project_briefs: ai_memory_hooks::ProjectBriefs::default(),
            cwd_probes: CwdProbes::default(),
            consolidate_on_session_end: false,
            session_consolidation_notify: None,
            profile_notify: None,
            capture_assistant_enabled: false,
            assistant_excerpt_max_bytes: 2000,
            claim_handoff_on_session_start: true,
            deliver_handoff_on_session_start: true,
            deliver_recovery_on_session_start: true,
            create_handoff_on_session_end: true,
            per_user_slots: false,
            subagent_sessions: Arc::new(tokio::sync::Mutex::new(SubagentSessionSet::default())),
            ingest_rate: Arc::new(tokio::sync::Mutex::new(IngestRateLimiter::new(0.0, 1.0))),
            home_dir: Some(home.to_string_lossy().into_owned()),
            trusted_proxy_identity: false,
            mid_session_routing: ai_memory_core::MidSessionRouting::default(),
            profile: ai_memory_core::profile::ProfileSettings::default(),
            ingest_drop_list: ai_memory_hooks::drop_list::IngestDropList::default(),
            record_tool_names: false,
            skip_wiki_checkpoints: true,
            index_file_paths: false,
        };
        let ws_state = WorkstreamState {
            writer: store.writer.clone(),
            reader: store.reader.clone(),
            sanitizer: sanitizer.clone(),
            wiki,
            data_dir: server_dir.clone(),
            home_dir: Some(home.to_string_lossy().into_owned()),
            trusted_proxy_identity: false,
        };
        // #2890: deterministically inject a transient refusal on the 8th
        // 512-event finish batch (the last of Page 1). The import must retry it
        // instead of silently stopping at 3,584 events.
        let fail_finish = FailFinishOnce {
            seen: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            fail_at: 8,
            failed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let app = hook_router(hook_state)
            .merge(workstream_router(ws_state))
            .layer(axum::middleware::from_fn_with_state(
                fail_finish.clone(),
                fail_finish_once,
            ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_url = format!("http://{addr}");
        let _server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let claude_args = |event: &str| {
            let mut args = antigravity_hook_args(event, &server_url);
            args.agent = "claude-code".to_string();
            args
        };
        let env = RuntimeEnv::with_process_env_for_tests(&[]);
        let bucket = ai_memory_workstream::claude_project_dir_name(&repo);
        let transcript_dir = home.join(".claude/projects").join(bucket);
        fs::create_dir_all(&transcript_dir).unwrap();

        // Part A: `Stop` imports 1 bounded page (4,096 events) and checkpoints
        // `source_cursor`; the next `Stop` imports the remaining 904 events!
        let sid_stop = "94e41265-4001-431c-828e-1c54953e59aa";
        let path_stop = transcript_dir.join(format!("{sid_stop}.jsonl"));
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("session-start"),
            serde_json::json!({
                "session_id": sid_stop,
                "cwd": repo,
                "transcript_path": path_stop,
            })
            .to_string(),
            &mut Vec::new(),
            |_, _| Ok(()),
            Some(home.clone()),
            env.clone(),
        )
        .await
        .unwrap();

        let mut raw_stop = String::with_capacity(700_000);
        for i in 0..5_000 {
            raw_stop.push_str(
                &serde_json::json!({
                    "type": "user",
                    "uuid": format!("stop-u-{i}"),
                    "sessionId": sid_stop,
                    "cwd": repo,
                    "message": {"role": "user", "content": format!("stop-turn-{i}")}
                })
                .to_string(),
            );
            raw_stop.push('\n');
        }
        fs::write(&path_stop, &raw_stop).unwrap();

        let fps = ai_memory_workstream::inspect_repository_fingerprints(&repo).unwrap();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("stop"),
            serde_json::json!({
                "session_id": sid_stop,
                "cwd": repo,
                "transcript_path": path_stop,
            })
            .to_string(),
            &mut Vec::new(),
            |_, _| Ok(()),
            Some(home.clone()),
            env.clone(),
        )
        .await
        .unwrap();

        let recent = store
            .reader
            .recent_workstreams(
                ws,
                proj,
                fps.repo_fingerprint.clone(),
                fps.worktree_fingerprint.clone(),
                5,
            )
            .await
            .unwrap();
        assert_eq!(recent.len(), 1);
        let ws_id = recent[0].workstream_id;
        let tail_after_stop1 = store
            .reader
            .search_workstream_events(ws_id, String::new(), 1, sanitizer.clone())
            .await
            .unwrap();
        assert_eq!(
            tail_after_stop1[0].sequence, 4_096,
            "first Stop must import Page 1 (4,096 events) and advance source_cursor"
        );
        assert!(
            fail_finish.failed.load(std::sync::atomic::Ordering::SeqCst),
            "the one-shot transient 429 must have been injected"
        );
        assert_eq!(tail_after_stop1[0].content, "stop-turn-4095");

        // Second Stop catches up the remaining 904 events from Page 1's cursor.
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("stop"),
            serde_json::json!({
                "session_id": sid_stop,
                "cwd": repo,
                "transcript_path": path_stop,
            })
            .to_string(),
            &mut Vec::new(),
            |_, _| Ok(()),
            Some(home.clone()),
            env.clone(),
        )
        .await
        .unwrap();

        let tail_after_stop2 = store
            .reader
            .search_workstream_events(ws_id, String::new(), 1, sanitizer.clone())
            .await
            .unwrap();
        assert_eq!(tail_after_stop2[0].sequence, 5_000);
        assert_eq!(tail_after_stop2[0].content, "stop-turn-4999");

        // Close `sid_stop` cleanly via SessionEnd (0 remaining delta events + 1 run_finished boundary event).
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("session-end"),
            serde_json::json!({
                "session_id": sid_stop,
                "cwd": repo,
                "transcript_path": path_stop,
            })
            .to_string(),
            &mut Vec::new(),
            |_, _| Ok(()),
            Some(home.clone()),
            env.clone(),
        )
        .await
        .unwrap();
        assert!(
            store
                .reader
                .active_managed_run_native_session_ids()
                .await
                .unwrap()
                .is_empty()
        );

        // Part B: `SessionEnd` catches up multiple pages (up to 4) in one invocation
        // while preserving stateful `[capture] ignore_paths` tool-call pairing across
        // the 4,096-event page split.
        let sid_end = "94e41265-4001-431c-828e-1c54953e59bb";
        let path_end = transcript_dir.join(format!("{sid_end}.jsonl"));
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("session-start"),
            serde_json::json!({
                "session_id": sid_end,
                "cwd": repo,
                "transcript_path": path_end,
            })
            .to_string(),
            &mut Vec::new(),
            |_, _| Ok(()),
            Some(home.clone()),
            env.clone(),
        )
        .await
        .unwrap();

        let mut raw_end = String::with_capacity(700_000);
        for i in 0..4_094 {
            raw_end.push_str(
                &serde_json::json!({
                    "type": "user",
                    "uuid": format!("end-u-{i}"),
                    "sessionId": sid_end,
                    "cwd": repo,
                    "message": {"role": "user", "content": format!("end-turn-{i}")}
                })
                .to_string(),
            );
            raw_end.push('\n');
        }
        raw_end.push_str(
            &serde_json::json!({
                "type": "assistant",
                "uuid": "end-calls",
                "sessionId": sid_end,
                "cwd": repo,
                "message": {
                    "role": "assistant",
                    "content": [
                        {"type": "tool_use", "id": "end-sec", "name": "Read", "input": {"file_path": repo.join("secrets/db.env")}},
                        {"type": "tool_use", "id": "end-pub", "name": "Read", "input": {"file_path": repo.join("src/main.rs")}}
                    ]
                }
            })
            .to_string(),
        );
        raw_end.push('\n');
        raw_end.push_str(
            &serde_json::json!({
                "type": "user",
                "uuid": "end-results",
                "sessionId": sid_end,
                "cwd": repo,
                "message": {
                    "role": "user",
                    "content": [
                        {"type": "tool_result", "tool_use_id": "end-sec", "content": "SESSION_END_SECRET_CANARY"},
                        {"type": "tool_result", "tool_use_id": "end-pub", "content": "SESSION_END_PUBLIC_CANARY"}
                    ]
                }
            })
            .to_string(),
        );
        raw_end.push('\n');
        for i in 4_096..5_000 {
            raw_end.push_str(
                &serde_json::json!({
                    "type": "assistant",
                    "uuid": format!("end-a-{i}"),
                    "sessionId": sid_end,
                    "cwd": repo,
                    "message": {"role": "assistant", "content": format!("end-turn-{i}")}
                })
                .to_string(),
            );
            raw_end.push('\n');
        }
        fs::write(&path_end, &raw_end).unwrap();

        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("session-end"),
            serde_json::json!({
                "session_id": sid_end,
                "cwd": repo,
                "transcript_path": path_end,
            })
            .to_string(),
            &mut Vec::new(),
            |_, _| Ok(()),
            Some(home.clone()),
            env.clone(),
        )
        .await
        .unwrap();

        let pub_hits = store
            .reader
            .search_workstream_events(
                ws_id,
                "SESSION_END_PUBLIC_CANARY".to_string(),
                10,
                sanitizer.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            pub_hits.len(),
            1,
            "stateful capture across SessionEnd pages must preserve the public cross-page ToolResult"
        );
        let sec_hits = store
            .reader
            .search_workstream_events(
                ws_id,
                "SESSION_END_SECRET_CANARY".to_string(),
                10,
                sanitizer.clone(),
            )
            .await
            .unwrap();
        assert!(
            sec_hits.is_empty(),
            "stateful capture across SessionEnd pages must drop the excluded cross-page ToolResult"
        );
        let tail_hits = store
            .reader
            .search_workstream_events(
                ws_id,
                "\"end-turn-4999\"".to_string(),
                10,
                sanitizer.clone(),
            )
            .await
            .unwrap();
        assert_eq!(tail_hits.len(), 1);

        // Part C (#2880): the same split, but an ordinary one-page `Stop` runs
        // first. Its window ends between the calls and their results, so it
        // reads on to the results instead of leaving them to the
        // `SessionEnd`, whose fresh capture state could not pair them.
        let sid_split = "94e41265-4001-431c-828e-1c54953e59cc";
        let path_split = transcript_dir.join(format!("{sid_split}.jsonl"));
        let split_payload = serde_json::json!({
            "session_id": sid_split,
            "cwd": repo,
            "transcript_path": path_split,
        })
        .to_string();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("session-start"),
            split_payload.clone(),
            &mut Vec::new(),
            |_, _| Ok(()),
            Some(home.clone()),
            env.clone(),
        )
        .await
        .unwrap();
        let raw_split = raw_end
            .replace(sid_end, sid_split)
            .replace("SESSION_END_SECRET_CANARY", "STOP_SPLIT_SECRET_CANARY")
            .replace("SESSION_END_PUBLIC_CANARY", "STOP_SPLIT_PUBLIC_CANARY");
        fs::write(&path_split, &raw_split).unwrap();
        for event in ["stop", "session-end"] {
            run_with_payload_in_home(
                Some(data_dir.clone()),
                claude_args(event),
                split_payload.clone(),
                &mut Vec::new(),
                |_, _| Ok(()),
                Some(home.clone()),
                env.clone(),
            )
            .await
            .unwrap();
        }
        let split_hits = |needle: &str| {
            store
                .reader
                .search_workstream_events(ws_id, needle.to_string(), 10, sanitizer.clone())
        };
        assert_eq!(
            split_hits("STOP_SPLIT_PUBLIC_CANARY").await.unwrap().len(),
            1,
            "a Stop window that splits a tool turn must keep the public ToolResult"
        );
        assert!(
            split_hits("STOP_SPLIT_SECRET_CANARY")
                .await
                .unwrap()
                .is_empty(),
            "the excluded ToolResult stays dropped"
        );
    }

    // ── #3521: AI_MEMORY_AUTH_TOKEN in native hook ───────────────────────

    /// Without `<data_dir>/auth-token` (for example inside `ai-jail`'s
    /// ephemeral private home), `AI_MEMORY_AUTH_TOKEN` in the captured
    /// environment authenticates spooled events, `GET /handoff`, background
    /// drainer handoff, and direct unspooled fallback delivery.
    #[tokio::test]
    async fn env_auth_token_authenticates_spool_handoff_and_drainer_without_token_file() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();

        let (batch_base, mut batch_requests) = serve_token_gated("env-jail-token").await;
        let env = RuntimeEnv::with_process_env_for_tests(&[(
            "AI_MEMORY_AUTH_TOKEN",
            "  env-jail-token \n",
        )]);

        // 1. Prompt spools as Static with the trimmed env token (no auth-token file).
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("user-prompt-submit", &batch_base),
            serde_json::json!({"session_id": "s-jail", "cwd": work, "prompt": "hi"}).to_string(),
            &mut stdout,
            |_, _| panic!("a prompt must only spool"),
            Some(tmp.path().to_path_buf()),
            env.clone(),
        )
        .await
        .unwrap();
        let entries = read_spooled_entries(&hook_spool::spool_dir(&data_dir));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].auth_mode, hook_spool::AuthMode::Static);
        assert_eq!(entries[0].token.as_deref(), Some("env-jail-token"));

        // 2. Stop passes the env token to the detached background drainer.
        let mut drained_token: Option<Option<String>> = None;
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("stop", &batch_base),
            serde_json::json!({"session_id": "s-jail", "cwd": work}).to_string(),
            &mut stdout,
            |_, live_token| {
                drained_token = Some(live_token.map(str::to_owned));
                Ok(())
            },
            Some(tmp.path().to_path_buf()),
            env.clone(),
        )
        .await
        .unwrap();
        assert_eq!(
            drained_token,
            Some(Some("env-jail-token".to_owned())),
            "background drainer must receive the env token when no flag is set"
        );

        // 3. SessionStart drains spooled events with the env bearer and sends
        //    the same bearer on GET /handoff.
        let (handoff_base, mut handoff_requests) = serve_requests("200 OK", "JAIL-HANDOFF").await;
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            kiro_hook_args("session-start", &handoff_base),
            serde_json::json!({"session_id": "s-jail", "cwd": work}).to_string(),
            &mut stdout,
            |_, _| Ok(()),
            Some(tmp.path().to_path_buf()),
            env.clone(),
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"JAIL-HANDOFF\n");

        let batch_seen = recorded(&mut batch_requests).await;
        assert!(
            batch_seen.iter().any(|r| r.contains("/hook/batch")
                && r.lines()
                    .any(|l| l.eq_ignore_ascii_case("authorization: Bearer env-jail-token"))),
            "token-gated server must accept spooled events with env bearer: {batch_seen:?}"
        );
        let handoff_seen = recorded(&mut handoff_requests).await;
        assert!(
            handoff_seen.iter().any(|r| r.starts_with("GET /handoff?")
                && r.lines()
                    .any(|l| l.eq_ignore_ascii_case("authorization: Bearer env-jail-token"))),
            "GET /handoff must carry env bearer: {handoff_seen:?}"
        );

        // 4. Unwritable data dir (spool fails) falls back to direct delivery
        //    still carrying the env bearer.
        let unwritable_dd = tmp.path().join("not-a-dir");
        std::fs::write(&unwritable_dd, b"block").unwrap();
        let (direct_base, mut direct_requests) = serve_token_gated("env-jail-token").await;
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(unwritable_dd),
            claude_args("user-prompt-submit", &direct_base),
            serde_json::json!({"session_id": "s-direct", "cwd": work, "prompt": "hi"}).to_string(),
            &mut stdout,
            |_, _| Ok(()),
            Some(tmp.path().to_path_buf()),
            env,
        )
        .await
        .unwrap();
        let direct_seen = recorded(&mut direct_requests).await;
        assert!(
            direct_seen.iter().any(|r| r.starts_with("POST /hook?")
                && r.lines()
                    .any(|l| l.eq_ignore_ascii_case("authorization: Bearer env-jail-token"))),
            "direct unspooled fallback must carry env bearer: {direct_seen:?}"
        );
    }

    /// Documented hook bearer precedence (`docs/users.md`): explicit
    /// `--auth-token` beats `AI_MEMORY_AUTH_TOKEN`, which beats
    /// `<data_dir>/auth-token`; blank values fall through instead of sending
    /// an empty bearer.
    #[tokio::test]
    async fn hook_auth_token_precedence_prefers_flag_then_env_then_file() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let payload =
            serde_json::json!({"session_id": "s-prec", "cwd": work, "prompt": "hi"}).to_string();

        let run_case =
            |case: &str, flag: Option<&str>, env_tok: Option<&str>, file_tok: Option<&str>| {
                let data_dir = tmp.path().join(case);
                let home = tmp.path().to_path_buf();
                let payload = payload.clone();
                let flag = flag.map(str::to_owned);
                let env_tok = env_tok.map(str::to_owned);
                let file_tok = file_tok.map(str::to_owned);
                async move {
                    if let Some(tok) = file_tok {
                        crate::config::store_hook_auth_token(&data_dir, &tok).unwrap();
                    }
                    let env = match env_tok {
                        Some(tok) => RuntimeEnv::default().with_auth_token_for_tests(tok),
                        None => RuntimeEnv::default(),
                    };
                    let mut args = claude_args("stop", "https://default.example");
                    args.auth_token = flag;
                    let mut drainer_token = None;
                    let mut stdout = Vec::new();
                    run_with_payload_in_home(
                        Some(data_dir.clone()),
                        args,
                        payload,
                        &mut stdout,
                        |_, live_token| {
                            drainer_token = Some(live_token.map(str::to_owned));
                            Ok(())
                        },
                        Some(home),
                        env,
                    )
                    .await
                    .unwrap();
                    let entries = read_spooled_entries(&hook_spool::spool_dir(&data_dir));
                    assert_eq!(entries.len(), 1);
                    (
                        entries[0].auth_mode,
                        entries[0].token.clone(),
                        drainer_token.flatten(),
                    )
                }
            };

        // Flag > env > file
        assert_eq!(
            run_case(
                "flag-wins",
                Some("  flag-tok "),
                Some("env-tok"),
                Some("file-tok")
            )
            .await,
            (
                hook_spool::AuthMode::Static,
                Some("flag-tok".into()),
                Some("flag-tok".into()),
            )
        );
        // Env > file (including when flag is blank whitespace)
        assert_eq!(
            run_case("env-wins", Some("   "), Some("env-tok"), Some("file-tok")).await,
            (
                hook_spool::AuthMode::Static,
                Some("env-tok".into()),
                Some("env-tok".into()),
            )
        );
        // Blank env falls through to file
        assert_eq!(
            run_case(
                "blank-env-uses-file",
                None,
                Some(" \t\n "),
                Some("file-tok")
            )
            .await,
            (
                hook_spool::AuthMode::Static,
                Some("file-tok".into()),
                Some("file-tok".into()),
            )
        );
        // Blank env with no file stays Anonymous (never an empty Static bearer)
        assert_eq!(
            run_case("blank-env-no-file", None, Some("   "), None).await,
            (hook_spool::AuthMode::Anonymous, None, None)
        );
    }

    /// An in-process `session-start` drain retries a 401-rejected static spool
    /// entry using the current `AI_MEMORY_AUTH_TOKEN` from `RuntimeEnv`
    /// without re-reading ambient process env.
    #[tokio::test]
    async fn session_start_in_process_drain_retries_401_with_env_auth_token() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let (base, mut requests) = serve_token_gated("rotated-env-token").await;

        let spool = hook_spool::spool_dir(&data_dir);
        let stale = hook_spool::entry_for(
            format!("{base}/hook?event=user-prompt-submit&agent=claude-code"),
            serde_json::json!({"session_id": "s-rot", "cwd": work, "prompt": "hi"}).to_string(),
            Some("stale-token"),
            false,
        );
        hook_spool::enqueue(&spool, &stale).unwrap();

        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("session-start", &base),
            serde_json::json!({"session_id": "s-rot", "cwd": work}).to_string(),
            &mut stdout,
            |_, _| Ok(()),
            Some(tmp.path().to_path_buf()),
            RuntimeEnv::default().with_auth_token_for_tests("rotated-env-token"),
        )
        .await
        .unwrap();

        assert_eq!(
            hook_spool::spool_len(&spool),
            0,
            "stranded entry must be recovered by session-start drain using env token"
        );
        let seen = recorded(&mut requests).await;
        assert!(
            seen.iter().any(|r| r.contains("/hook/batch")
                && r.lines()
                    .any(|l| l.eq_ignore_ascii_case("authorization: Bearer rotated-env-token"))),
            "retry request must present the rotated env bearer: {seen:?}"
        );
    }

    /// Adversarial (Row 11d, #992 / #3521): an ambient `AI_MEMORY_AUTH_TOKEN`
    /// belongs to the install default and must never be sent to a
    /// marker-selected server profile (neither in spooled events nor on
    /// `GET /handoff`). The unmarked repository in the same data dir proves
    /// the env token is active for the install default (legitimate control).
    #[tokio::test]
    async fn server_profile_route_never_leaks_env_auth_token() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let work = tmp.path().join("work");
        let (profile_base, mut profile_requests) = serve_requests("200 OK", "B-HANDOFF").await;
        let (default_base, mut default_requests) = serve_requests("200 OK", "A-HANDOFF").await;

        let profiled = repo_with_marker(&work, "profiled", "server = \"team-b\"\n");
        let plain = repo_with_marker(&work, "plain", "workspace = \"w\"\n");
        register_profile(
            &data_dir,
            "team-b",
            &profile_base,
            &[&profiled],
            Some("tok-b"),
        );
        crate::config::store_hook_auth_token(&data_dir, "INSTALL-TOKEN").unwrap();
        let env = RuntimeEnv::default().with_auth_token_for_tests("AMBIENT-ENV-SECRET");

        // Attack: marker selects team-b while AI_MEMORY_AUTH_TOKEN is set.
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            kiro_hook_args("session-start", &default_base),
            serde_json::json!({"session_id": "s-prof", "cwd": profiled}).to_string(),
            &mut stdout,
            |_, _| Ok(()),
            Some(tmp.path().to_path_buf()),
            env.clone(),
        )
        .await
        .unwrap();
        assert_eq!(stdout, b"B-HANDOFF\n");

        let profile_seen = recorded(&mut profile_requests).await;
        assert!(
            profile_seen.iter().any(|r| r.starts_with("GET /handoff?")
                && r.lines()
                    .any(|l| l.eq_ignore_ascii_case("authorization: Bearer tok-b"))),
            "{profile_seen:?}"
        );
        assert!(
            profile_seen
                .iter()
                .all(|r| !r.contains("AMBIENT-ENV-SECRET") && !r.contains("INSTALL-TOKEN")),
            "profile server must never receive ambient env or install tokens: {profile_seen:?}"
        );
        assert_eq!(first_request(&mut default_requests).await, None);

        // Also check spooled prompt isolation vs. install-default control.
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("user-prompt-submit", &default_base),
            serde_json::json!({"session_id": "s-prof", "cwd": profiled, "prompt": "p"}).to_string(),
            &mut stdout,
            |_, _| panic!("a prompt must only spool"),
            Some(tmp.path().to_path_buf()),
            env.clone(),
        )
        .await
        .unwrap();
        let mut stdout = Vec::new();
        run_with_payload_in_home(
            Some(data_dir.clone()),
            claude_args("user-prompt-submit", &default_base),
            serde_json::json!({"session_id": "s-plain", "cwd": plain, "prompt": "p"}).to_string(),
            &mut stdout,
            |_, _| panic!("a prompt must only spool"),
            Some(tmp.path().to_path_buf()),
            env,
        )
        .await
        .unwrap();

        let entries = read_spooled_entries(&hook_spool::spool_dir(&data_dir));
        let profiled_entry = entries
            .iter()
            .find(|e| e.profile.as_deref() == Some("team-b"))
            .expect("profiled prompt spooled");
        assert_eq!(profiled_entry.token.as_deref(), Some("tok-b"));
        let default_entry = entries
            .iter()
            .find(|e| e.profile.is_none())
            .expect("unrouted control prompt spooled");
        assert_eq!(
            default_entry.token.as_deref(),
            Some("AMBIENT-ENV-SECRET"),
            "control: install-default checkout still uses AI_MEMORY_AUTH_TOKEN"
        );
    }
}
